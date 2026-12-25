mod availability;
mod bootstrap;
mod calendar;
mod date_group;
mod event_form;
pub(crate) mod jump_date;
mod keymap;
mod keys;
mod notes;
mod reminders;
#[cfg(test)]
mod theme_switch_tests;
mod thread_position;
mod tier;
mod today;
mod types;

pub use availability::{Availability, FreeBusyKey, AVAILABILITY_DEBOUNCE, AVAILABILITY_INTERVAL};
#[cfg(any(test, feature = "test-support"))]
pub use calendar::test_clock;
pub use calendar::{calendar_now, day_part, DayPart};
pub use date_group::{date_group, DateGroup};
pub use event_form::{EventCalendarChoice, EventEdit, EventForm, EventFormRow, RepeatPattern};
pub use keymap::{
    dump_json, dump_markdown, help_sections, hint_bindings, leader_is_view_agnostic,
    palette_actions, palette_match_text, palette_row, prefix_continuations, resolve,
    view_switch_bindings, Chord, Guard, KeyAction, KeyBinding, KeyCtx, KEYMAP,
};
pub use notes::{
    note_instruction, note_state_of, NoteCounts, NotePrompt, NotePromptOutcome, NoteTarget,
    NotesOverlay, PreviewNote,
};
pub use reminders::SNOOZE_MINUTES;
pub use tier::{width_tier, Tier, MEDIUM_MIN_WIDTH, WIDE_MIN_WIDTH};
pub use today::TodayAgenda;
pub use types::*;

use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

/// Top-level application state.
pub struct App {
    pub focus: Focus,
    /// The active top-level view (#0033). `Mail` is the full email client;
    /// `Contacts` (#0033) and `Calendar` (#0034) are the two content panes.
    /// Key dispatch and rendering branch on this; the mail-specific proxy
    /// fields below are the active `MailView` projected flat (parked in
    /// `mail_view` on switch).
    pub view: View,
    /// Parked mail-view state, restored when the user switches back to `Mail`
    /// (mirrors the `AccountState` proxy pattern; see `MailView`).
    pub mail_view: MailView,
    /// Contacts view state (#0033): read-only list + fuzzy search + detail
    /// pane over the local contacts index. Loaded lazily on first switch.
    pub contacts_view: ContactsView,
    /// Calendar view state (#0034, PERSO-200): the events of every account
    /// `calendar.view` answers, in an agenda, a day or a week layout. Loaded
    /// lazily on first switch.
    pub calendar_view: CalendarView,
    /// The calendar reminders that fired and wait for the user (PERSO-255),
    /// as `calendar.reminders` last answered and `calendar.reminder` added.
    pub reminders: Vec<mp_protocol::reminder::CalendarReminder>,
    /// The daemon's id of this TUI's connection, from the latest
    /// `state.bootstrap`: a `calendar.reminder` naming it as its
    /// `presenter_connection` is this TUI's to notify.
    pub connection: Option<u64>,
    /// The profile this TUI runs on, `None` for the default one (PERSO-176):
    /// the hint bar names it, so the demo profile cannot pass for the real
    /// mailbox.
    pub profile: Option<String>,
    pub running: bool,
    pub terminal_width: u16,
    pub terminal_height: u16,

    // Multi-account
    pub accounts: Vec<AccountState>,
    pub active_account: usize,

    // --- Fields proxied from active account (kept in sync) ---
    pub mailboxes: Vec<MailboxInfo>,
    pub sidebar_index: usize,
    pub active_mailbox: usize,
    pub mailbox_counts: Vec<usize>,
    pub mailbox_unread: Vec<usize>,
    /// Full entry list of the active mailbox, shared with the cache slot
    /// (P2). Never filtered: the search view is expressed by `visible`.
    /// Mutate only through `with_emails_mut`.
    pub emails: Arc<Vec<EmailEntry>>,
    /// Indices into `emails` forming the current view (search-filtered,
    /// or all entries when no search is active). `list_index` indexes
    /// into THIS vec; rendering, navigation and selection all go through
    /// it. Invariant: `visible == filter(search_query, emails)` -- every
    /// reassignment of `emails` must call `rebuild_visible`.
    pub visible: Vec<usize>,
    pub list_index: usize,
    /// Lines the email list pane showed on the last paint, its rows and the
    /// date headings between them (the pane's inner height), written by the
    /// renderer so the paging keys (`Ctrl+d`/`Ctrl+u`, `PgDn`/`PgUp`) move by
    /// what the user actually sees. `0` until the first paint.
    pub list_viewport_rows: u16,
    /// The armed leader prefix, if any. Two leaders exist (#0033 follow-up):
    /// `' '` (Space) arms the view switcher (`Space m/c/a`), `'g'` arms the
    /// list-scoped `gg`/`G` jumps. `None` when no leader is pending. A pressed
    /// continuation only fires the row whose `prefix` matches, so the two
    /// leaders never cross-arm.
    pub pending_prefix: Option<char>,
    pub headers_scroll: u16,
    pub preview_scroll: u16,
    pub selection: HashSet<EntryKey>,
    pub email_cache: Vec<Option<Arc<Vec<EmailEntry>>>>,
    /// The body behind the preview pane, read on selection and memoised
    /// (#0038 scope item 5). Refreshed by [`App::refresh_preview_body`] in
    /// the step before a frame.
    pub preview_body: PreviewBody,
    /// The preview reads' answers, sent by the session thread and landed by
    /// [`App::take_preview_answers`].
    preview_answers: (
        std::sync::mpsc::Sender<PreviewAnswer>,
        std::sync::mpsc::Receiver<PreviewAnswer>,
    ),
    /// The open message's place in its conversation in a flat list, read
    /// by `message.thread` beside the body (PERSO-429). See
    /// [`App::conversation_position`].
    pub(crate) thread_positions: thread_position::ThreadPositions,
    /// The parsed invite behind the preview pane's event card, memoised the
    /// same way (#0038 scope item 6). See [`PreviewInvite`].
    pub preview_invite: PreviewInvite,
    /// The attachments behind the reader's chips, memoised the same way
    /// (PERSO-429). See [`PreviewAttachments`].
    pub preview_attachments: PreviewAttachments,
    /// The wrapped/styled lines behind the preview pane, memoised by
    /// `(body epoch, body width, theme revision)` (#0093, narrowed in #0109,
    /// the theme added in PERSO-440). Rebuilt from
    /// [`App::preview_body`] only when one of those moves, so a scroll or an
    /// unrelated keypress reuses the parse instead of redoing it. Refreshed
    /// inside [`crate::ui::preview::render_reader`], the one place that
    /// knows the body's width.
    pub(crate) preview_lines: crate::ui::preview::PreviewLinesCache,
    pub search_query: String,
    /// Zoom the focused pane to the whole content area (#TKT-0044).
    ///
    /// A bool rather than a `Focus`: what is zoomed is always *the focused
    /// pane*, herdr-style, so `Tab` under a zoom moves the zoom with the focus
    /// instead of leaving a zoomed pane the keyboard no longer drives. Session
    /// state like `flagged_only`, not per-account state: a zoom the user armed
    /// deliberately survives an account or mailbox switch.
    pub zoomed: bool,
    /// Narrow the list to flagged messages only (#0079).
    ///
    /// A read-side view over `EmailEntry::flagged`, which already mirrors
    /// `messages.flags`: no server call and no queue op is involved, and the
    /// toggle composes with the `/` search rather than replacing it (the
    /// visible set is the intersection). It is session state, not per-account
    /// state: it survives a mailbox or account switch, the way a filter the
    /// user armed deliberately should.
    pub flagged_only: bool,
    /// Narrow the list to the messages that carry a note (PERSO-315), the
    /// flagged view's twin over `EmailEntry::note`: session state, composed
    /// with the search and the flagged view as one more intersection.
    pub noted_only: bool,
    /// The jump-to-date prompt's buffer while it is armed, `None` when it is
    /// not (#0017).
    ///
    /// Session state like `flagged_only`, and deliberately not a `Focus`
    /// variant: the prompt takes the keyboard for the two seconds a date is
    /// typed and changes nothing about which pane is focused, so a `Focus`
    /// would have to be restored afterwards and every pane-border rule would
    /// have to learn about it. The `Option` is the whole state machine:
    /// `Some` means armed, and the key handler and the list renderer both
    /// read exactly that.
    pub jump_date_input: Option<String>,
    /// The attach-file prompt's buffer while it is armed, `None` when it is not
    /// (#0098).
    ///
    /// The same one-`Option` state machine as [`Self::jump_date_input`]: it
    /// borrows the search slot's one-line input while the user types a path,
    /// takes the keyboard until Enter or Esc, and changes nothing about which
    /// pane is focused. `Some` means armed; the key handler and the list
    /// renderer both read exactly that.
    pub attach_file_input: Option<String>,
    /// The note prompt `n` opened over the list (PERSO-315), `None` when it
    /// is not armed: the one-`Option` state machine of the two prompts
    /// above, borrowing the same one-line slot.
    pub note_prompt: Option<NotePrompt>,
    /// The note the reading pane shows above the body (PERSO-315).
    pub preview_note: PreviewNote,
    /// Bumped by every `note.changed`, so the reading pane's band reads its
    /// note again (PERSO-315).
    pub notes_epoch: u64,
    /// Every account's notes counted by state, by account name, for the
    /// sidebar's agent notes (PERSO-429): from `note.list` at the startup
    /// bootstrap and from each `note.changed`. Kept for every account, so
    /// an account switch shows the new account's counts with no daemon call.
    pub note_tally: std::collections::HashMap<String, NoteCounts>,
    /// The active account's timed events of today, for the sidebar's today
    /// agenda (PERSO-429), see [`TodayAgenda`].
    pub today: TodayAgenda,
    pub archive_server_name: String,
    pub drafts_dir: Option<PathBuf>,
    pub account_config: mp_core::config::AccountConfig,

    // --- Global state ---
    pub pending_actions: VecDeque<Action>,
    /// The single active modal overlay (#0032). Exactly one overlay is
    /// renderable at a time by construction; `Overlay::None` is the normal
    /// mail view.
    pub overlay: Overlay,
    /// A persistent error that arrived (from a background result) while
    /// another overlay was already open (#0032). We do not clobber the
    /// active overlay; instead we surface a transient status-line notice
    /// and hold the error here, promoting it to `Overlay::Error` the
    /// moment the active overlay closes (see `promote_pending_error`).
    pub pending_error: Option<PersistentError>,
    pub status_message: Option<String>,
    pub status_ticks: u8,
    pub help_scroll: u16,
    pub help_filter: String,
    pub help_filter_active: bool,

    pub bg_count: usize,
    pub bg_spin_tick: usize,
    /// Monotonic counter guarding background mailbox loads (P1 step 2).
    /// Every `request_mailbox_load` bumps it and stamps the spawned walk;
    /// a `BgResult::MailboxLoaded` whose stamp no longer matches (the user
    /// switched account/mailbox, requested a newer reload, or mutated the
    /// list optimistically) is dropped in `tui/bg.rs`.
    pub mailbox_load_generation: u64,
    /// The cursor an account was parked with, anchor and row number, while
    /// its open mailbox is read again after the switch back. The load that
    /// delivers the list takes it; opening another mailbox or filtering drops it.
    pub(crate) awaited_cursor: Option<(Option<CursorAnchor>, usize)>,
    /// A message the next mailbox load should put the cursor on, set by the
    /// conversation overlay's Enter jump (#0008). It survives the async
    /// mailbox load that a cross-mailbox jump triggers: `switch_mailbox`
    /// consumes it on a cache hit, and `BgResult::MailboxLoaded` consumes it
    /// when the fresh list arrives. Cleared the moment it lands, so it never
    /// hijacks a later unrelated mailbox switch.
    pub pending_select: Option<MessageRef>,
    /// The row a notes-list jump waits for (PERSO-315), by the selector the
    /// note carried: a note names its mail by selector, not by store row.
    /// Consumed like [`Self::pending_select`].
    pub pending_select_selector: Option<String>,
    pub queued_action: Option<Action>,
    /// The undo-send hold the daemon is counting down, as its last
    /// `send.hold_*` event described it (`SND-04`, P6-U2).
    ///
    /// What this client renders and nothing more: the timer, the parked send
    /// and the decision to fire are the daemon's, so a hold another window
    /// armed shows here too and `U` cancels it from either. `None` between
    /// holds, and the moment one fires or is cancelled.
    ///
    /// Derived from [`App::holds`]: the most recently armed hold still
    /// counting down, which is the one `U` cancels and the status line shows.
    pub hold: Option<mp_protocol::send::HoldStatus>,
    /// Every hold still counting down, in arm order.
    ///
    /// Nothing refuses a second send inside the first one's window, so two
    /// holds can be armed at once; each `send.hold_*` event updates or removes
    /// only its own entry, and [`App::hold`] is re-derived from the last one.
    pub holds: Vec<mp_protocol::send::HoldStatus>,
    /// The daemon's checks that are not ok, by name, as last landed in the
    /// activity log: the status and the sentence.
    ///
    /// What keeps a re-bootstrap from logging a held warning again: the
    /// snapshot's array is the daemon's whole current list, so a check this
    /// map already holds with the same status and detail is skipped, and the
    /// map is then replaced by the snapshot. A `diagnostic.check_changed`
    /// updates it, and an ok one removes its entry. The desktop's `knownCheck`
    /// is the same rule.
    pub held_checks:
        std::collections::BTreeMap<String, (mp_protocol::diagnostic::CheckStatus, String)>,
    /// The outbox rows, by account and id, whose stopped retries this session
    /// has said (PERSO-330), so each is said once; the desktop keeps the same
    /// set per window.
    pub retry_stops_told: std::collections::BTreeSet<(String, i64)>,
    /// The outbox rows whose edited draft was said this session, by account
    /// and row id ([`Self::tell_retry_stops`]).
    pub draft_notes_told: std::collections::BTreeSet<(String, i64)>,
    pub last_save_dir: Option<PathBuf>,

    pub status_log: VecDeque<StatusEntry>,
    pub show_activity_log: bool,

    // Activity log overlay scratch state (overlay presence is Overlay::Activity)
    pub activity_filter: String,
    pub activity_filter_active: bool,
    /// The lowest level the overlay lists, cycled by its `l` (PERSO-218).
    pub activity_level: ActivityLevelFilter,
    pub activity_scroll: u16,

    // Server search overlay scratch state (overlay presence is Overlay::Search)
    pub search_form: SearchForm,
    pub server_search_focus: SearchOverlayFocus,
    pub server_search_results: Vec<SearchResultEntry>,
    pub server_search_index: usize,
    pub server_search_headers_scroll: u16,
    pub server_search_scroll: u16,
    pub server_search_loading: bool,
    pub server_search_status: Option<String>,
    pub server_search_scope_label: String,
    /// Bumped on every submit; a `BgResult::ServerSearch` or
    /// `BgResult::SearchHitFetched` carrying an older value is stale and
    /// dropped (#0105).
    pub server_search_generation: u64,
    /// The `message.search_server` operation whose hits the overlay is
    /// currently showing, `None` between searches (`LST-08`, #0126).
    ///
    /// A `message.server_hit` event carries the operation id and no
    /// generation, which is what a fast retype needs: two searches in flight
    /// are two ids, and the one this is not is dropped. The generation counter
    /// stays for the settle, which lands through the operation table.
    pub server_search_operation: Option<String>,
    /// The order every search asks for, `S` in the results list cycling it
    /// (PERSO-273): newest first until then, the daemon's own default.
    pub search_order: mp_protocol::listing::SearchOrder,
    /// The order the daemon echoed for the local pass's hits, `None` when it
    /// listed none; what the overlay names, rather than what it asked for,
    /// because a daemon from before PERSO-273 ranks whatever it is asked.
    pub server_search_local_order: Option<mp_protocol::listing::SearchOrder>,
    /// The order the settle echoed for the server's hits, `None` before the
    /// settle or when the server listed none.
    pub server_search_server_order: Option<mp_protocol::listing::SearchOrder>,
    /// The search the overlay last ran, which `S` runs again in the next
    /// order; `None` until one ran.
    pub server_search_last: Option<LastSearch>,
    /// Whether the running search's hits take the focus into the results
    /// list: those of a search the form submitted do, those of a search run
    /// again (`S`, a rollback) leave it where the user is (PERSO-286).
    pub server_search_moves_focus: bool,

    // Config (loaded once at startup)
    pub global_config: mp_core::config::GlobalConfig,
    /// The canonical name of the theme this TUI draws in, which the command
    /// palette marks as current (PERSO-440).
    pub theme_name: &'static str,
    /// The config.toml a theme picked from the palette is saved to:
    /// [`App::new`]'s, `None` for every other constructor (the tests and
    /// [`App::from_bootstrap`]), which switch without writing.
    pub theme_file: Option<PathBuf>,

    /// The daemon session this TUI runs on (P5-U2), or `None` for an `App`
    /// built without one: every unit test, every golden frame, and
    /// `App::from_bootstrap`, which is handed a snapshot someone else fetched.
    ///
    /// Owned by the `App` rather than by `run_loop` so the query layer
    /// (P5-U3/U4) can issue a call from wherever it already has `&mut App`,
    /// which is everywhere. Dropping it closes the socket, so quitting the TUI
    /// ends the session without a teardown path having to remember to.
    pub session: Option<super::session::Session>,

    /// What this client remembers about the daemon's event stream (P5-U8): the
    /// instance whose revisions are comparable, the watermark inside it, and
    /// the operations this client started and has not seen finish.
    ///
    /// On the `App` rather than in a thread-local because it is model state:
    /// two `App`s in one process (a test, a future second window) may not share
    /// a watermark, and an operation belongs to the client that started it.
    pub events: super::events::EventState,

    /// Which accounts' received mailboxes list as conversations (#0142), and
    /// the `tui.json` that remembers the ones turned off with `tc`.
    ///
    /// [`App::new`] reads the file and groups every account it does not name;
    /// every other constructor is a test's and starts flat with nowhere to
    /// write, so a golden frame of the flat list stays flat and a test turns
    /// the mode on with [`App::set_conversation_mode`]. The Drafts mailbox
    /// stays the flat `draft.list` whatever this holds.
    pub list_modes: crate::prefs::ListModes,
    /// The coalesced re-stream of a conversation list (#0142): at most one
    /// listing in flight and one owed, however many deltas arrive.
    pub restream: Restream,
    /// The daemon's patch contract and the patches logged behind a read in
    /// flight (T3, [`crate::patch`]).
    pub patches: crate::patch::Patches,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// How many preview-query spans this thread has opened, for the test that
    /// pins "one span per cursor move".
    ///
    /// Thread-local because the store fixtures are
    /// ([`mp_core::config::test_env::TestDataDir`], #0077): a process-wide
    /// counter would be bumped by whichever other test happened to paint a
    /// preview at the same moment, and the assertion would flake.
    pub static PREVIEW_QUERY_SPANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The most bytes of a body the preview pane asks for (T1): far more than a
/// pane shows, so its scroll never runs short, and a 10 MiB message costs a
/// cursor move this much rather than the whole of it. The reader, focused or
/// zoomed, reads the whole body.
pub const PREVIEW_BODY_LIMIT: usize = 64 * 1024;

/// One preview read come back: the key it was sent for, whether the row is
/// a conversation member (whose recipients the headers pane needs), and what
/// it read, `None` for a refusal the log has already explained.
struct PreviewAnswer {
    key: BodyKey,
    member: bool,
    /// The band's note key the read asked the note for, `None` when it did
    /// not ask.
    note_key: Option<(String, u64)>,
    preview: Option<mp_client::queries::MessagePreview>,
}

/// Open the preview-query timing span, the one place that names it.
///
/// The log prefix is exactly `[TIMING] tui_preview_query`, beside the existing
/// `[TIMING] tui_draw` (one per paint) and `[TIMING] store_open` (one per store
/// handle), so `rg '\[TIMING\] tui_preview_query'` over the log file separates
/// the preview read from the rest of the paint (#0118 P0-U5).
///
/// The test counter lives here rather than at the call site so it cannot drift
/// away from the span it is supposed to count.
fn preview_query_span(context: String) -> mp_core::timing::TimingSpan {
    #[cfg(any(test, feature = "test-support"))]
    PREVIEW_QUERY_SPANS.with(|n| n.set(n.get() + 1));
    mp_core::timing::TimingSpan::with_context("tui_preview_query", context)
}

impl App {
    pub fn new() -> Self {
        // A config warning (a key the load ignored, PERSO-118) is not pushed
        // here: the daemon's `config_loaded` check carries it into the
        // activity log through the bootstrap snapshot and, after an edit, a
        // `diagnostic.check_changed`. `App::held_checks` keeps a reconnect's
        // snapshot from logging the same warning again.
        let global_config = mp_core::config::load_global_config().unwrap_or_default();

        // Select the TUI theme once, before the first frame. Unknown names
        // warn (surfaced in the activity log below) and fall back to the
        // default theme instead of failing.
        let theme_warning = super::theme::init(&global_config.theme);
        // The icon set the same way: once, before the first frame.
        let glyphs_warning = crate::glyphs::init(&global_config.glyphs);

        let accounts: Vec<AccountState> = global_config
            .accounts
            .iter()
            .map(|ac| AccountState::new(ac.clone()))
            .collect();

        let mut app = Self::shell(global_config, accounts);
        app.theme_file = Some(mp_core::config::config_path());

        // The conversation list's per-account choice (#0142), before the
        // first mailbox load reads it. A file that cannot be read starts the
        // TUI with every account grouped and says so in the status log.
        let (list_modes, prefs_warning) =
            crate::prefs::ListModes::load(crate::prefs::tui_prefs_path());
        app.list_modes = list_modes;

        app.load_from_account(0);
        // The active mailbox is NOT loaded here (#0003 two-phase startup):
        // `load_emails` opens the store, and the first open runs the full
        // `PRAGMA integrity_check`, which is exactly the ~240 ms this ticket
        // moves off the first-paint path. `run_loop` opens every account's
        // store on a background thread after the first `terminal.draw`;
        // `BgResult::AccountOpened` for the active account then triggers this
        // load against the already-validated store. The list starts empty and
        // fills in a beat later, which is the whole point.

        if let Some(warning) = theme_warning {
            app.push_status(warning, StatusLevel::Warning);
        }
        if let Some(warning) = glyphs_warning {
            app.push_status(warning, StatusLevel::Warning);
        }
        if let Some(warning) = prefs_warning {
            app.push_status(warning, StatusLevel::Warning);
        }

        app
    }

    /// Everything an `App` is besides its accounts: the frozen defaults of a
    /// freshly started TUI.
    ///
    /// Extracted from [`App::new`] for [`App::from_bootstrap`], which builds
    /// its accounts from a daemon snapshot rather than from `config.toml` and
    /// must not diverge from `new` in any of the ~90 fields that have nothing
    /// to do with either. It opens nothing, walks nothing and mirrors nothing:
    /// the caller runs `load_from_account` once it has decided which account is
    /// active.
    pub(super) fn shell(
        global_config: mp_core::config::GlobalConfig,
        accounts: Vec<AccountState>,
    ) -> Self {
        Self {
            focus: Focus::List,
            view: View::Mail,
            mail_view: MailView::default(),
            contacts_view: ContactsView::default(),
            calendar_view: CalendarView::default(),
            reminders: Vec::new(),
            connection: None,
            profile: mp_core::profile::active(),
            running: true,
            terminal_width: 0,
            terminal_height: 0,
            accounts,
            active_account: 0,
            mailboxes: Vec::new(),
            sidebar_index: 0,
            active_mailbox: 0,
            mailbox_counts: Vec::new(),
            mailbox_unread: Vec::new(),
            emails: Arc::new(Vec::new()),
            visible: Vec::new(),
            list_index: 0,
            list_viewport_rows: 0,
            pending_prefix: None,
            headers_scroll: 0,
            preview_scroll: 0,
            selection: HashSet::new(),
            email_cache: Vec::new(),
            preview_body: PreviewBody::default(),
            preview_answers: std::sync::mpsc::channel(),
            thread_positions: Default::default(),
            preview_invite: PreviewInvite::default(),
            preview_attachments: PreviewAttachments::default(),
            preview_lines: Default::default(),
            search_query: String::new(),
            flagged_only: false,
            noted_only: false,
            zoomed: false,
            jump_date_input: None,
            attach_file_input: None,
            note_prompt: None,
            preview_note: PreviewNote::default(),
            notes_epoch: 0,
            note_tally: std::collections::HashMap::new(),
            today: TodayAgenda::default(),
            archive_server_name: "Archive".to_string(),
            drafts_dir: None,
            account_config: mp_core::config::AccountConfig::default(),
            pending_actions: VecDeque::new(),
            overlay: Overlay::None,
            pending_error: None,
            status_message: None,
            status_ticks: 0,
            help_scroll: 0,
            help_filter: String::new(),
            help_filter_active: false,
            bg_count: 0,
            bg_spin_tick: 0,
            mailbox_load_generation: 0,
            awaited_cursor: None,
            pending_select: None,
            pending_select_selector: None,
            queued_action: None,
            hold: None,
            holds: Vec::new(),
            held_checks: std::collections::BTreeMap::new(),
            retry_stops_told: std::collections::BTreeSet::new(),
            draft_notes_told: std::collections::BTreeSet::new(),
            last_save_dir: None,
            status_log: VecDeque::new(),
            show_activity_log: true,
            activity_filter: String::new(),
            activity_filter_active: false,
            activity_level: ActivityLevelFilter::All,
            activity_scroll: 0,
            search_form: SearchForm::default(),
            server_search_focus: SearchOverlayFocus::Field(SearchField::From),
            server_search_results: Vec::new(),
            server_search_index: 0,
            server_search_headers_scroll: 0,
            server_search_scroll: 0,
            server_search_loading: false,
            server_search_status: None,
            server_search_scope_label: "All".to_string(),
            server_search_generation: 0,
            server_search_operation: None,
            search_order: Default::default(),
            server_search_local_order: None,
            server_search_server_order: None,
            server_search_last: None,
            server_search_moves_focus: true,
            global_config,
            theme_name: super::theme::active_name(),
            theme_file: None,
            session: None,
            events: super::events::EventState::default(),
            list_modes: crate::prefs::ListModes::default(),
            restream: Restream::default(),
            patches: crate::patch::Patches::default(),
        }
    }

    /// Bare App for unit tests: no config load, no directory walks, no
    /// accounts. Tests populate `emails` / `email_cache` / `mailboxes`
    /// directly.
    #[cfg(any(test, feature = "test-support"))]
    pub fn default_for_tests() -> Self {
        Self {
            focus: Focus::List,
            view: View::Mail,
            mail_view: MailView::default(),
            contacts_view: ContactsView::default(),
            calendar_view: CalendarView::default(),
            reminders: Vec::new(),
            connection: None,
            profile: None,
            running: true,
            terminal_width: 0,
            terminal_height: 0,
            accounts: Vec::new(),
            active_account: 0,
            mailboxes: Vec::new(),
            sidebar_index: 0,
            active_mailbox: 0,
            mailbox_counts: Vec::new(),
            mailbox_unread: Vec::new(),
            emails: Arc::new(Vec::new()),
            visible: Vec::new(),
            list_index: 0,
            list_viewport_rows: 0,
            pending_prefix: None,
            headers_scroll: 0,
            preview_scroll: 0,
            selection: HashSet::new(),
            email_cache: Vec::new(),
            preview_body: PreviewBody::default(),
            preview_answers: std::sync::mpsc::channel(),
            thread_positions: Default::default(),
            preview_invite: PreviewInvite::default(),
            preview_attachments: PreviewAttachments::default(),
            preview_lines: Default::default(),
            search_query: String::new(),
            flagged_only: false,
            noted_only: false,
            zoomed: false,
            jump_date_input: None,
            attach_file_input: None,
            note_prompt: None,
            preview_note: PreviewNote::default(),
            notes_epoch: 0,
            note_tally: std::collections::HashMap::new(),
            today: TodayAgenda::default(),
            archive_server_name: "Archive".to_string(),
            drafts_dir: None,
            account_config: mp_core::config::AccountConfig::default(),
            pending_actions: VecDeque::new(),
            overlay: Overlay::None,
            pending_error: None,
            status_message: None,
            status_ticks: 0,
            help_scroll: 0,
            help_filter: String::new(),
            help_filter_active: false,
            bg_count: 0,
            bg_spin_tick: 0,
            mailbox_load_generation: 0,
            awaited_cursor: None,
            pending_select: None,
            pending_select_selector: None,
            queued_action: None,
            hold: None,
            holds: Vec::new(),
            held_checks: std::collections::BTreeMap::new(),
            retry_stops_told: std::collections::BTreeSet::new(),
            draft_notes_told: std::collections::BTreeSet::new(),
            last_save_dir: None,
            status_log: VecDeque::new(),
            show_activity_log: true,
            activity_filter: String::new(),
            activity_filter_active: false,
            activity_level: ActivityLevelFilter::All,
            activity_scroll: 0,
            search_form: SearchForm::default(),
            server_search_focus: SearchOverlayFocus::Field(SearchField::From),
            server_search_results: Vec::new(),
            server_search_index: 0,
            server_search_headers_scroll: 0,
            server_search_scroll: 0,
            server_search_loading: false,
            server_search_status: None,
            server_search_scope_label: "All".to_string(),
            server_search_generation: 0,
            server_search_operation: None,
            search_order: Default::default(),
            server_search_local_order: None,
            server_search_server_order: None,
            server_search_last: None,
            server_search_moves_focus: true,
            global_config: mp_core::config::GlobalConfig::default(),
            theme_name: super::theme::active_name(),
            theme_file: None,
            session: None,
            events: super::events::EventState::default(),
            list_modes: crate::prefs::ListModes::default(),
            restream: Restream::default(),
            patches: crate::patch::Patches::default(),
        }
    }

    // ---------------------------------------------------------------
    // Account state sync
    // ---------------------------------------------------------------

    pub(crate) fn save_to_account(&mut self) {
        // A cursor still waiting for its list is parked again as it was.
        let (cursor_ref, list_index) = self.awaited_cursor.take().unwrap_or_else(|| {
            let anchor = self.selected_email().and_then(CursorAnchor::parked);
            (anchor, self.list_index)
        });
        if let Some(acct) = self.accounts.get_mut(self.active_account) {
            acct.sidebar_index = self.sidebar_index;
            acct.active_mailbox = self.active_mailbox;
            acct.mailbox_counts = self.mailbox_counts.clone();
            acct.mailbox_unread = self.mailbox_unread.clone();
            acct.list_index = list_index;
            acct.cursor_ref = cursor_ref;
            acct.headers_scroll = self.headers_scroll;
            acct.preview_scroll = self.preview_scroll;
            acct.selection = self.selection.clone();
            acct.email_cache = self.email_cache.clone();
            acct.search_query = self.search_query.clone();
        }
    }

    pub(crate) fn load_from_account(&mut self, idx: usize) {
        if let Some(acct) = self.accounts.get(idx) {
            self.mailboxes = acct.mailboxes.clone();
            self.sidebar_index = acct.sidebar_index;
            self.active_mailbox = acct.active_mailbox;
            self.mailbox_counts = acct.mailbox_counts.clone();
            self.mailbox_unread = acct.mailbox_unread.clone();
            self.list_index = acct.list_index;
            self.headers_scroll = acct.headers_scroll;
            self.preview_scroll = acct.preview_scroll;
            self.selection = acct.selection.clone();
            self.email_cache = acct.email_cache.clone();
            self.search_query = acct.search_query.clone();
            self.archive_server_name = acct.archive_server_name.clone();
            self.drafts_dir = acct.drafts_dir.clone();
            self.account_config = acct.account_config.clone();
        }
    }

    // ---------------------------------------------------------------
    // View switching (#0033)
    // ---------------------------------------------------------------

    /// Switch the active top-level view. Parks the current mail-view proxy
    /// state on the way out and restores it on the way back in (mirroring the
    /// account save/load pattern). No-op when already on `target`.
    ///
    /// `Mail` and the two content views (`Contacts`, `Calendar`) each own their
    /// state; switching into one lazily loads it on the first visit.
    pub fn switch_view(&mut self, target: View) {
        if target == self.view {
            return;
        }
        // Any pending leader chord is consumed by the switch.
        self.pending_prefix = None;
        if self.view == View::Mail {
            self.save_to_mail_view();
        }
        self.view = target;
        if target == View::Mail {
            self.load_from_mail_view();
        }
        if target == View::Contacts {
            self.ensure_contacts_loaded();
        }
        if target == View::Calendar {
            self.ensure_calendar_loaded();
        }
    }

    /// Park the mail view's transient proxy state (mirrors `save_to_account`).
    fn save_to_mail_view(&mut self) {
        self.mail_view.focus = self.focus;
    }

    /// Restore the mail view's transient proxy state (mirrors
    /// `load_from_account`).
    fn load_from_mail_view(&mut self) {
        self.focus = self.mail_view.focus;
    }

    // -- Contacts view (#0033) -------------------------------------------

    /// Ask the daemon for the active account's contact index the first time
    /// the Contacts view is shown, off the UI thread ([`Action::LoadContacts`]).
    /// The index is `contact.search`'s with an empty query: the cache file is
    /// the daemon's, and a search with no index builds one there. A rebuild is
    /// only triggered by the manual refresh key.
    pub fn ensure_contacts_loaded(&mut self) {
        if self.contacts_view.loaded || self.contacts_view.loading {
            return;
        }
        self.contacts_view.list_index = 0;
        self.request_contacts();
    }

    /// Queue one [`Action::LoadContacts`] for the active account, superseding
    /// any request still in flight.
    ///
    /// Not while the daemon is still opening the account's store (PERSO-109):
    /// it would refuse the read, and the refusal is no failure to show. The
    /// status line says the account is opening, as a mailbox switch does, the
    /// view stays unloaded, and the account's `ready` asks again
    /// ([`Self::reload_contacts`]).
    pub fn request_contacts(&mut self) {
        if let Some(account) = self
            .accounts
            .get(self.active_account)
            .filter(|account| account.opening)
        {
            let name = account.account_config.name.clone();
            self.contacts_view.generation += 1;
            self.contacts_view.loading = false;
            self.contacts_view.loaded = false;
            self.set_status_level(format!("Opening {name}..."), StatusLevel::Progress);
            return;
        }
        self.contacts_view.generation += 1;
        self.contacts_view.loading = true;
        let generation = self.contacts_view.generation;
        self.push_action(Action::LoadContacts { generation });
    }

    /// The active account's index changed (`contact.changed`, or a rebuild
    /// this client ran settled): ask for it again now when the Contacts view
    /// or a compose wizard is showing, keeping the query, and on the next
    /// show otherwise.
    pub fn reload_contacts(&mut self) {
        self.contacts_view.loaded = false;
        if self.view == View::Contacts || self.compose_wizard().is_some() {
            self.request_contacts();
        }
    }

    /// The index a compose wizard completes recipients from: the one the
    /// Contacts view holds once the daemon has answered, else `None` with a
    /// request queued, which fills the wizard when it lands.
    pub fn compose_contacts(&mut self) -> Option<Box<mp_core::contacts::ContactIndex>> {
        if self.contacts_view.loaded {
            return self.contacts_view.index.clone().map(Box::new);
        }
        if !self.contacts_view.loading {
            self.request_contacts();
        }
        None
    }

    /// Land a `contact.search` answer for the active account: the view's
    /// index and matches, an open compose wizard's completion, and the cache
    /// guard's refusal of a build the search ran, on the status line as the
    /// CLI prints it on stderr.
    pub fn land_contacts(
        &mut self,
        account_index: usize,
        generation: u64,
        result: Result<crate::queries::ContactsAnswer, String>,
    ) {
        if account_index != self.active_account || generation != self.contacts_view.generation {
            return;
        }
        self.contacts_view.loading = false;
        self.contacts_view.loaded = true;
        match result {
            Ok(answer) => {
                if let Some(line) = answer.refused.as_ref().and_then(|refused| {
                    mp_client::format::refused_rebuild_line(
                        &refused.saved,
                        refused.contacts,
                        refused.kept,
                    )
                }) {
                    self.set_status_level(line, StatusLevel::Warning);
                }
                self.contacts_view.index = answer.index;
            }
            Err(e) => {
                self.set_status_level(format!("Contacts: {e}"), StatusLevel::Error);
            }
        }
        self.recompute_contact_matches();
        let index = self.contacts_view.index.clone().map(Box::new);
        if let Some(wizard) = self.compose_wizard_mut() {
            wizard.contacts = index;
        }
    }

    /// Empty the Contacts view when the account changes, so the pane never
    /// shows a stale account's contacts; the next show asks again. The request
    /// counter survives, so an answer still in flight for the previous account
    /// is dropped when it lands.
    pub fn reset_contacts_view(&mut self) {
        self.contacts_view = ContactsView {
            generation: self.contacts_view.generation,
            ..ContactsView::default()
        };
    }

    // The manual refresh key's rebuild is `Action::RefreshContacts` and
    // `contact.rebuild` since #0126: a walk over every row of every mailbox is
    // a durable operation the daemon reports, not a synchronous store query
    // this process runs on the UI thread. Its four status lines, #0053's two
    // refusals among them, are `tui::bg::apply_contacts_rebuild`'s.

    /// Recompute the fuzzy-matched address list for the current query, clamping
    /// the cursor. Called after any query edit, index (re)load, or refresh.
    pub fn recompute_contact_matches(&mut self) {
        let query = self.contacts_view.query.clone();
        let matches: Vec<String> = match &self.contacts_view.index {
            Some(index) => mp_core::contacts::search(index, &query, usize::MAX)
                .into_iter()
                .map(|m| m.contact.address.clone())
                .collect(),
            None => Vec::new(),
        };
        self.contacts_view.matches = matches;
        let len = self.contacts_view.matches.len();
        if len == 0 {
            self.contacts_view.list_index = 0;
        } else if self.contacts_view.list_index >= len {
            self.contacts_view.list_index = len - 1;
        }
    }

    /// The `Contact` currently selected in the Contacts list, if any.
    pub fn selected_contact(&self) -> Option<&mp_core::contacts::Contact> {
        let index = self.contacts_view.index.as_ref()?;
        let addr = self
            .contacts_view
            .matches
            .get(self.contacts_view.list_index)?;
        index.contacts.get(addr)
    }

    pub fn active_kind(&self) -> MailboxKind {
        self.mailboxes
            .get(self.active_mailbox)
            .map(|m| m.kind)
            .unwrap_or(MailboxKind::Inbox)
    }

    pub fn active_label(&self) -> &str {
        self.mailboxes
            .get(self.active_mailbox)
            .map(|m| m.label.as_str())
            .unwrap_or("Mail")
    }

    /// The keymap context the next keystroke will be dispatched in, used by the
    /// mode/hint bar to show the live continuations from `KEYMAP`. Overlays
    /// take precedence over a text input, and a text input over pane focus
    /// (mirroring `handle_key`'s dispatcher).
    pub fn key_context(&self) -> Option<KeyCtx> {
        match &self.overlay {
            Overlay::Search => Some(KeyCtx::ServerSearch),
            Overlay::Activity => Some(KeyCtx::Activity),
            Overlay::Help => Some(KeyCtx::Help),
            // The event card's keys depend on the event, so the hint bar
            // reads them from the card itself (PERSO-270).
            Overlay::EventCard(_) => Some(KeyCtx::EventCard),
            // The notes list's keys, unless its prompt has the keyboard.
            Overlay::Notes(overlay) if overlay.prompt.is_none() => Some(KeyCtx::Notes),
            Overlay::Notes(_) => None,
            // Modal overlays (confirm / pickers / rsvp / error / compose) have
            // their own inline chips; the hint bar defers to them.
            Overlay::Confirm(_)
            | Overlay::Compose(_)
            | Overlay::Attachment(_)
            | Overlay::Account(_)
            | Overlay::Dir(_)
            | Overlay::Mailbox(_)
            | Overlay::Signatures(_)
            | Overlay::BlockSender(_)
            | Overlay::BlockedSenders(_)
            | Overlay::Rsvp(_)
            | Overlay::EventForm(_)
            | Overlay::EventRemove(_)
            | Overlay::EventScope(_)
            | Overlay::Calendars(_)
            | Overlay::Reminders(_)
            | Overlay::Thread(_)
            | Overlay::Palette(_)
            | Overlay::Error(_) => None,
            // A text input has the keyboard ([`Self::text_input`]): every key
            // is a character of its text, so there is no hint row.
            Overlay::None if self.text_input().is_some() => None,
            // Contacts view (#0033): the list pane owns the hint bar.
            Overlay::None if self.view == View::Contacts => Some(KeyCtx::Contacts),
            // Calendar view (#0034): the agenda list owns the hint bar.
            Overlay::None if self.view == View::Calendar => Some(KeyCtx::Calendar),
            // Any other non-Mail view has no pane; only the view-agnostic Global
            // surface is live, so the hint bar shows Global (filtered to
            // view-agnostic bindings in the renderer).
            Overlay::None if self.view != View::Mail => Some(KeyCtx::Global),
            Overlay::None => match self.focus {
                Focus::Sidebar => Some(KeyCtx::Sidebar),
                Focus::List => Some(KeyCtx::List),
                Focus::Headers => Some(KeyCtx::Headers),
                Focus::Preview => Some(KeyCtx::Preview),
                // The metadata filter is a text input, answered above;
                // compose field editing has no hint row either.
                Focus::Search | Focus::ComposeWizard => None,
            },
        }
    }

    /// The pending leader prefix, if any (`' '` for the Space view switcher,
    /// `'g'` for the list `gg`/`G` jumps). Drives the hint bar's continuation
    /// view.
    pub fn pending_prefix(&self) -> Option<char> {
        self.pending_prefix
    }

    /// A human name for a pending family leader, for the which-key popup title
    /// (#0092). Falls back to the bare key for anything unnamed.
    pub fn prefix_family_name(prefix: char) -> &'static str {
        match prefix {
            'f' => "find",
            'c' => "compose",
            'g' => "go",
            't' => "thread",
            's' => "system",
            ' ' => "view",
            _ => "keys",
        }
    }

    /// The continuations to show in the which-key popup for the pending
    /// prefix, each with its description (#0092).
    pub fn prefix_popup_rows(&self) -> Vec<(&'static str, &'static str)> {
        self.pending_continuations()
            .into_iter()
            .map(|kb| (kb.keys, kb.desc))
            .collect()
    }

    /// The continuations of the pending prefix that the which-key popup and
    /// the hint bar show, gathered from the contexts the dispatcher resolves
    /// a key in ([`Self::dispatch_contexts`]) and deduped by their display
    /// key, in table order. Empty when no prefix is pending. A row with no
    /// keys to show is left out, and so is one the dispatcher would not run:
    /// a mail-specific Global row off Mail ([`Self::runs_in_view`]), and a
    /// row guarded to several accounts (`ga`) with one account; the other
    /// guards stay advisory here.
    pub fn pending_continuations(&self) -> Vec<&'static KeyBinding> {
        let Some(p) = self.pending_prefix else {
            return Vec::new();
        };
        let mut rows: Vec<&'static KeyBinding> = Vec::new();
        for ctx in self.dispatch_contexts() {
            for kb in prefix_continuations(ctx, p) {
                if kb.keys.is_empty() || rows.iter().any(|row| row.keys == kb.keys) {
                    continue;
                }
                if kb.guard == Guard::MultiAccount && self.accounts.len() < 2 {
                    continue;
                }
                if !self.runs_in_view(ctx, kb.action) {
                    continue;
                }
                rows.push(kb);
            }
        }
        rows
    }

    /// The local directory of the active mailbox, which only Drafts has.
    ///
    /// Drafts are the one local-only thing in the product: `.md` files an
    /// agent or `$EDITOR` writes. Every other mailbox is store rows and has no
    /// directory to return -- the tree the sidebar used to point at was
    /// deleted at the store cutover (#0064).
    pub fn active_drafts_dir(&self) -> Option<PathBuf> {
        match self.mailboxes.get(self.active_mailbox)?.kind {
            MailboxKind::Drafts => Some(self.drafts_dir()),
            _ => None,
        }
    }

    /// Where this account's drafts live.
    pub fn drafts_dir(&self) -> PathBuf {
        self.drafts_dir
            .clone()
            .unwrap_or_else(|| mp_core::config::drafts_dir(self.account_name()))
    }

    pub fn active_server_mailbox(&self) -> String {
        self.mailboxes
            .get(self.active_mailbox)
            .and_then(|m| m.server_name.clone())
            .unwrap_or_else(|| "INBOX".to_string())
    }

    pub fn account_name(&self) -> &str {
        &self.account_config.name
    }

    /// Whether the active account is a Graph account with its app
    /// registration configured.
    pub fn is_graph(&self) -> bool {
        graph_configured(&self.account_config)
    }

    /// What `account.credentials` answered for the active account, `None`
    /// until it lands.
    pub fn active_credentials(&self) -> Option<Credentials> {
        self.accounts
            .get(self.active_account)
            .and_then(|acct| acct.credentials)
    }

    /// Ask `account.credentials` again for the account at `index`: a sign-in
    /// since the startup answer may have granted the calendar scope, whose
    /// absence the Calendar view's banner reads (PERSO-200). A failed read
    /// keeps the answer already held.
    pub fn refresh_credentials(&mut self, index: usize) {
        let Some(name) = self
            .accounts
            .get(index)
            .map(|acct| acct.account_config.name.clone())
        else {
            return;
        };
        let Some(queries) = self.queries() else {
            return;
        };
        match super::queries::account_credentials(queries, &name) {
            Ok(credentials) => self.accounts[index].credentials = Some(credentials),
            Err(e) => log::warn!("[queries] the credentials of {name}: {e:#}"),
        }
    }

    /// An `account:<name>` health check moved, or a `calendar:<name>` one,
    /// which reports an EWS calendar's login (PERSO-256): the daemon refuses
    /// or accepts the account's login again (PERSO-296), which
    /// `account.credentials` answers as `rejected_logins`, so the account's
    /// answer is read again. The check's detail is the daemon's sentence and
    /// is not parsed here. A check about anything else reads nothing.
    pub fn on_account_check(&mut self, check: &str) {
        let Some(account) = check
            .strip_prefix("account:")
            .or_else(|| check.strip_prefix("calendar:"))
        else {
            return;
        };
        if let Some(index) = self
            .accounts
            .iter()
            .position(|acct| acct.account_config.name == account)
        {
            self.refresh_credentials(index);
        }
    }

    /// The login of the account at `index` the server rejected, as the
    /// daemon last answered (PERSO-296).
    pub fn login_rejected(&self, index: usize) -> Option<mp_protocol::account::RejectedLogin> {
        self.accounts
            .get(index)
            .and_then(|acct| acct.credentials)
            .and_then(|credentials| credentials.rejected_login)
    }

    /// [`AccountState::has_imap`] for the active account.
    pub fn has_imap(&self) -> bool {
        self.account_config.auth_method != mp_core::config::AuthMethod::Graph
            && self.active_credentials().is_none_or(|c| c.imap)
    }

    /// [`AccountState::has_smtp`] for the active account.
    pub fn has_smtp(&self) -> bool {
        self.account_config.auth_method != mp_core::config::AuthMethod::Graph
            && self.active_credentials().is_none_or(|c| c.smtp)
    }

    pub fn account_index_by_from(&self, from: &str) -> usize {
        let lower = from.to_lowercase();
        self.accounts
            .iter()
            .position(|acct| lower.contains(&acct.account_config.default_from.to_lowercase()))
            .unwrap_or(self.active_account)
    }

    /// The `messages.mailbox` key of the focused mailbox, for scoping the
    /// local FTS pass of a Current-Mailbox search (#0105).
    pub fn current_local_mailbox_key(&self) -> Option<String> {
        self.mailboxes.get(self.active_mailbox).map(mailbox_key)
    }

    /// The `messages.mailbox` key of the mailbox an `in:` clause named,
    /// matched the way [`Self::search_target_by_name`] matches (#0105).
    pub fn local_mailbox_key_by_name(&self, name: &str) -> Option<String> {
        self.mailbox_by_name(name).map(mailbox_key)
    }

    /// The sidebar mailbox `name` names: its store key, then its label, then
    /// its server name, as the daemon and `mp` resolve one (#0141,
    /// [`mp_protocol::state::pick_mailbox`]).
    fn mailbox_by_name(&self, name: &str) -> Option<&MailboxInfo> {
        fn names(m: &MailboxInfo) -> mp_protocol::state::MailboxNames<'_> {
            mp_protocol::state::MailboxNames {
                slug: &m.id,
                label: &m.label,
                server: m.server_name.as_deref(),
            }
        }
        mp_protocol::state::pick_mailbox(&self.mailboxes, name, names)
    }

    /// The focused mailbox as a single [`SearchTarget`] for the form's
    /// "Current Mailbox" scope (#0086b). `None` when the focused mailbox is a
    /// local-only view with no server name.
    pub fn current_mailbox_target(&self) -> Option<SearchTarget> {
        let m = self.mailboxes.get(self.active_mailbox)?;
        Some(SearchTarget {
            server_name: m.server_name.clone()?,
            label: m.label.clone(),
        })
    }

    pub fn search_target_by_name(&self, name: &str) -> Option<SearchTarget> {
        self.mailbox_by_name(name).and_then(|m| {
            Some(SearchTarget {
                server_name: m.server_name.clone()?,
                label: m.label.clone(),
            })
        })
    }

    pub fn find_mailbox_by_kind(&self, kind: MailboxKind) -> Option<usize> {
        self.mailboxes.iter().position(|m| m.kind == kind)
    }

    /// Make the account named `name` the active one before the first frame,
    /// which is `mp -A <account>` with no subcommand. The name is matched the
    /// way the CLI matches `-A`, ignoring case; a name no account carries
    /// leaves the first account active and answers `false`.
    pub fn open_on_account(&mut self, name: &str) -> bool {
        match self
            .accounts
            .iter()
            .position(|acct| acct.account_config.name.eq_ignore_ascii_case(name))
        {
            Some(idx) => {
                self.switch_account(idx);
                true
            }
            None => false,
        }
    }

    pub fn switch_account(&mut self, idx: usize) {
        if idx >= self.accounts.len() || idx == self.active_account {
            return;
        }
        self.save_to_account();
        self.active_account = idx;
        self.accounts[idx].has_unseen = false;
        self.load_from_account(idx);
        // Contacts are per-account; drop the previous account's index so the
        // Contacts view reloads lazily for the newly-active account (#0033).
        self.reset_contacts_view();
        if self.view == View::Contacts {
            self.ensure_contacts_loaded();
        }
        // The Calendar view shows every account's events (PERSO-200), so an
        // account switch keeps its layout, its day and its cursor.
        // The cursor identity to restore is the INCOMING account's own,
        // saved when it was last parked -- the outgoing account's path
        // can never appear in this account's list.
        let anchor = self
            .accounts
            .get(idx)
            .and_then(|acct| acct.cursor_ref.clone());
        let am = self.active_mailbox;
        let target_opening = self.accounts.get(idx).is_some_and(|a| a.opening);
        if let Some(cached) = self.email_cache.get(am).and_then(|c| c.as_ref()) {
            self.emails = Arc::clone(cached);
        } else if target_opening {
            // The destination account's store has not opened yet (#0003
            // two-phase startup): its background open is still in flight and
            // its counts are zero. Show an empty list with a clear status and
            // let the pending `BgResult::AccountOpened` load this mailbox once
            // the store is validated -- racing it with a second open here
            // would run the integrity check twice on the same file.
            let name = self
                .accounts
                .get(idx)
                .map(|a| a.account_config.name.clone())
                .unwrap_or_default();
            self.emails = Arc::new(Vec::new());
            self.set_status_level(format!("Opening {name}..."), StatusLevel::Progress);
        } else if let Some(mb) = self.mailboxes.get(am) {
            // Cache miss: same off-thread load as `switch_mailbox` (P1
            // step 2) -- show an empty list + loading status until the
            // new account's entries arrive via `BgResult::MailboxLoaded`.
            let label = mb.label.clone();
            self.emails = Arc::new(Vec::new());
            self.set_status_level(format!("Loading {label}..."), StatusLevel::Progress);
            self.request_mailbox_load(am);
        } else {
            self.emails = Arc::new(Vec::new());
        }
        // Reapply the restored account's search query to the fresh list.
        // (Pre-P2, the raw cache was restored even with a saved query, so
        // the filter was silently lost on switch-back; now it survives.)
        self.rebuild_visible();
        // Put the cursor back on the email it sat on when this account was
        // parked; fall back to the saved index, clamped to the filtered
        // view. On a cache miss the list is empty here, and the cursor waits
        // for `BgResult::MailboxLoaded` to deliver the entries.
        if self.email_cache.get(am).is_none_or(|c| c.is_none()) {
            self.awaited_cursor = Some((anchor.clone(), self.list_index));
        }
        self.restore_cursor(anchor, self.list_index);
        self.focus = Focus::List;
    }

    pub fn update(&mut self, msg: Message) -> Option<Message> {
        match msg {
            Message::Key(key) => self.handle_key(key),
            Message::Resize(w, h) => {
                self.terminal_width = w;
                self.terminal_height = h;
                None
            }
            Message::MailboxChanged { account_index } => {
                if account_index == self.active_account {
                    self.push_action_dedup(Action::Fetch);
                } else if let Some(acct) = self.accounts.get_mut(account_index) {
                    acct.has_unseen = true;
                }
                None
            }
            Message::Quit => {
                // Quitting mid-hold was refused until P6-U2, because the hold
                // lived in this process and closing the window would have
                // dropped a send the user confirmed. The daemon owns the timer
                // now and has its own rule for a window that goes away -- the
                // send survives while another client watches, and the *last*
                // client leaving cancels it and leaves the draft approved -- so
                // a refusal here would only make that rule unreachable.
                self.running = false;
                None
            }
        }
    }

    pub fn push_status(&mut self, message: String, level: StatusLevel) {
        if self.status_log.len() >= STATUS_LOG_CAPACITY {
            self.status_log.pop_front();
        }
        self.status_log.push_back(StatusEntry {
            timestamp: chrono::Local::now(),
            message,
            level,
            seen: false,
        });
    }

    /// Log `message` as a line the server-search overlay says as it lands,
    /// so it counts as seen and raises no pill.
    fn push_shown_status(&mut self, message: String, level: StatusLevel) {
        self.push_status(message, level);
        if let Some(entry) = self.status_log.back_mut() {
            entry.seen = true;
        }
    }

    /// How many warnings and errors of the activity log have not been on
    /// screen, and whether an error is among them (PERSO-429): the narrow
    /// status line's pill, since one card draws no activity card. `said`
    /// is the entry the same line says as its message, left out.
    pub fn unseen_alerts(&self, said: Option<usize>) -> (usize, bool) {
        self.status_log
            .iter()
            .enumerate()
            .filter(|&(at, entry)| !entry.seen && Some(at) != said)
            .fold((0, false), |(count, error), (_, entry)| match entry.level {
                StatusLevel::Error => (count + 1, true),
                StatusLevel::Warning => (count + 1, error),
                _ => (count, error),
            })
    }

    /// The activity log's entry at `at` was on screen, said as the narrow
    /// status line's message.
    pub fn mark_status_seen(&mut self, at: usize) {
        if let Some(entry) = self.status_log.get_mut(at) {
            entry.seen = true;
        }
    }

    /// The activity card drew the `newest` latest entries of the log: they
    /// count as seen, the older ones it left above its rows do not.
    pub fn mark_activity_drawn(&mut self, newest: usize) {
        for entry in self.status_log.iter_mut().rev().take(newest) {
            entry.seen = true;
        }
    }

    /// The activity log overlay is on screen: every entry in it counts as
    /// seen.
    pub fn mark_activity_seen(&mut self) {
        for entry in &mut self.status_log {
            entry.seen = true;
        }
    }

    // ---------------------------------------------------------------
    // Pane zoom (#TKT-0044)
    // ---------------------------------------------------------------

    /// The pane a zoom would fill the content area with, or `None` when the
    /// current focus is not a pane that can be zoomed.
    ///
    /// `Focus::Search` maps to the list: the `/` prompt is drawn inside the
    /// list pane, so zooming "the search" means zooming the list it filters.
    /// `Focus::ComposeWizard` maps to nothing, because the wizard is an
    /// overlay over the whole frame and already owns it.
    pub fn zoom_target(&self) -> Option<Focus> {
        match self.focus {
            Focus::Sidebar => Some(Focus::Sidebar),
            Focus::List | Focus::Search => Some(Focus::List),
            Focus::Headers => Some(Focus::Headers),
            Focus::Preview => Some(Focus::Preview),
            Focus::ComposeWizard => None,
        }
    }

    /// The pane the renderer must draw alone, or `None` for the normal split.
    ///
    /// Zoom is Mail-view state: the other two views are a list and a detail
    /// card that already resize themselves, and the dispatcher never fires
    /// `z` there (`KeyAction::is_view_agnostic`). Leaving the flag alone on a
    /// view switch is deliberate -- a user who zooms the preview, glances at
    /// the calendar and comes back finds the preview still zoomed.
    pub fn zoomed_pane(&self) -> Option<Focus> {
        if !self.zoomed || self.view != View::Mail {
            return None;
        }
        self.zoom_target()
    }

    /// Toggle the zoom on the focused pane (#TKT-0044).
    ///
    /// A focus that names no pane (the compose wizard) says so instead of
    /// silently arming a zoom that would take effect later, somewhere else.
    pub fn toggle_zoom(&mut self) {
        if self.zoom_target().is_none() {
            self.set_status("Nothing to zoom here.".to_string());
            return;
        }
        self.zoomed = !self.zoomed;
    }

    pub fn set_status(&mut self, msg: String) {
        self.push_status(msg.clone(), StatusLevel::Info);
        self.status_message = Some(msg);
        self.status_ticks = 12;
    }

    pub fn set_status_level(&mut self, msg: String, level: StatusLevel) {
        self.push_status(msg.clone(), level);
        self.status_message = Some(msg);
        self.status_ticks = 12;
    }

    /// Say `msg` on the line the user is looking at (PERSO-216).
    ///
    /// The server-search overlay clears the screen beneath it and paints only
    /// its own line, so with the overlay open the message goes there; it still
    /// lands in the activity log, as a status line does. Anywhere else it is
    /// the status line.
    pub fn set_visible_status(&mut self, msg: String, level: StatusLevel) {
        if matches!(self.overlay, Overlay::Search) {
            self.push_shown_status(msg.clone(), level);
            self.server_search_status = Some(msg);
        } else {
            self.set_status_level(msg, level);
        }
    }

    pub fn tick_status(&mut self) {
        if self.bg_count > 0 {
            return;
        }
        if self.status_ticks > 0 {
            self.status_ticks -= 1;
            if self.status_ticks == 0 {
                self.status_message = None;
            }
        }
    }

    /// Move the cursor to the first visible row dated on or before `target`
    /// (#0017), and say on the status line where it landed.
    ///
    /// The list is newest first (`date_sort DESC`, see `store::read`), so
    /// "jump to 2024-03" means the newest message that is not after it, and
    /// stepping further back is `j`. Nothing is filtered: the rows above and
    /// below stay exactly where they were, which is the difference between
    /// this and `/`.
    ///
    /// A binary search over the visible rows rather than a scan, because the
    /// mailboxes this key exists for are the ones with thousands of rows. Rows
    /// with no usable date sort last in SQL and are treated here as older than
    /// everything, which keeps the sequence the search needs monotone.
    pub fn jump_to_date(&mut self, target: chrono::NaiveDate) {
        if self.visible.is_empty() {
            self.set_status("No emails to jump through".to_string());
            return;
        }
        // `true` once the row is at or before the target: false...false,
        // true...true over a newest-first list, so `partition_point` is the
        // first row on or before it.
        let at_or_before = |i: usize| -> bool {
            let Some(entry) = self.list_order_row(i) else {
                return true;
            };
            match jump_date::day_of_sort_key(entry.list_date_sort()) {
                Some(day) => day <= target,
                None => true,
            }
        };
        let mut lo = 0usize;
        let mut hi = self.visible.len();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if at_or_before(mid) {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }

        let human = target.format("%Y-%m-%d");
        if lo == self.visible.len() {
            // Every row is newer than the target: the oldest is as far back as
            // this mailbox goes, so land there and say why it is not the date
            // that was asked for.
            self.list_index = self.visible.len() - 1;
            self.set_status(format!(
                "Nothing on or before {human}; oldest message instead"
            ));
        } else {
            self.list_index = lo;
            let landed = self
                .selected_email()
                .map(|e| e.date_display.clone())
                .unwrap_or_default();
            self.set_status(format!("Jumped to {human} ({landed})"));
        }
        self.headers_scroll = 0;
        self.preview_scroll = 0;
    }

    pub fn selected_email(&self) -> Option<&EmailEntry> {
        self.visible
            .get(self.list_index)
            .and_then(|&i| self.emails.get(i))
    }

    /// The row whose date places visible row `i` in the list's order: the row
    /// itself, or the header of an expanded member, since a member sits under
    /// its conversation whatever its own date (#0142).
    fn list_order_row(&self, i: usize) -> Option<&EmailEntry> {
        let mut at = i;
        loop {
            let entry = self.emails.get(*self.visible.get(at)?)?;
            if entry.member_mailbox().is_none() || at == 0 {
                return Some(entry);
            }
            at -= 1;
        }
    }

    // ---------------------------------------------------------------
    // The conversation list (#0142)
    // ---------------------------------------------------------------

    /// Whether mailbox `idx` of the active account lists as conversations.
    pub fn mailbox_lists_conversations(&self, idx: usize) -> bool {
        self.list_modes.grouped(&self.account_config.name)
            && self
                .mailboxes
                .get(idx)
                .is_some_and(|mb| mb.kind != MailboxKind::Drafts)
    }

    /// Whether the open mailbox lists as conversations.
    pub fn conversation_mode(&self) -> bool {
        self.mailbox_lists_conversations(self.active_mailbox)
    }

    /// Turn the conversation list on or off for the active account, dropping
    /// every list it has cached in the other mode and reloading the open one.
    pub fn set_conversation_mode(&mut self, on: bool) -> bool {
        let name = self.account_config.name.clone();
        let changed = self.list_modes.set(&name, on);
        if changed {
            self.selection.clear();
            self.invalidate_all_caches();
            self.reload_current_mailbox();
        }
        changed
    }

    /// `tc`: flip the active account between the conversation list and the
    /// flat list, remember it in `tui.json`, and say which it is now.
    ///
    /// The save re-reads `tui.json` and changes only this account's entry, so
    /// another TUI's choice survives. A write that fails, or a file that
    /// failed to load and so is left alone, keeps the new mode for this run
    /// and warns, since the list on screen is already the one the user asked
    /// for.
    pub fn toggle_conversation_mode(&mut self) {
        let name = self.account_config.name.clone();
        let on = !self.list_modes.grouped(&name);
        self.set_conversation_mode(on);
        let state = if on { "on" } else { "off" };
        if let Err(e) = self.list_modes.persist(&name) {
            self.set_status_level(
                format!("Conversation view {state} for {name}, not saved: {e:#}"),
                StatusLevel::Warning,
            );
            return;
        }
        let drafts = if self.find_mailbox_by_kind(MailboxKind::Drafts) == Some(self.active_mailbox)
        {
            " (Drafts stays flat)"
        } else {
            ""
        };
        self.set_status(format!("Conversation view {state} for {name}{drafts}"));
    }

    /// A `Theme: <name>` row of the command palette (PERSO-440): draw every
    /// view in `name` from the next frame, at the terminal's colour depth,
    /// and save it to config.toml's `theme` key for the next start.
    ///
    /// The TUI writes the key itself rather than through the daemon, which
    /// never reads it (the theme is client-side presentation); the write
    /// shares the daemon's `config.toml.lock` and keeps every other byte of
    /// the file. A save that fails keeps the new theme for this run and
    /// warns, as `tc` does, since the screen already shows what the user
    /// picked.
    pub fn switch_theme(&mut self, name: &str) {
        let canonical = match super::theme::switch(name) {
            Ok(canonical) => canonical,
            Err(e) => {
                self.set_status_level(e, StatusLevel::Warning);
                return;
            }
        };
        self.theme_name = canonical;
        self.global_config.theme = canonical.to_string();
        let Some(file) = self.theme_file.clone() else {
            self.set_status(format!("Theme {canonical}"));
            return;
        };
        match crate::theme_key::save_theme(&file, canonical) {
            Ok(()) => self.set_status(format!("Theme {canonical}, saved to config.toml")),
            Err(e) => self.set_status_level(
                format!("Theme {canonical} for this session, not saved: {e:#}"),
                StatusLevel::Warning,
            ),
        }
    }

    /// The threads of the open list drawn expanded, which a re-stream expands
    /// again.
    pub fn expanded_threads(&self) -> Vec<String> {
        self.emails
            .iter()
            .filter_map(|e| e.header().filter(|h| h.expanded))
            .map(|h| h.thread_id.clone())
            .collect()
    }

    /// Re-read the open conversation list, coalesced (#0142).
    ///
    /// A row delta cannot be folded into a conversation list: it carries no
    /// `thread_id`, and a delta about Sent changes a conversation listed in
    /// the inbox. So every change of the account owes a fresh listing: a row
    /// delta, a `state.remove` of a message or a draft, a `draft.changed`, and
    /// the counts invalidate of any of its mailboxes, which is how the daemon
    /// announces a message change at all. The coalescing is what keeps a sync
    /// burst of hundreds of them to two streams: one in flight, and one owed
    /// that starts when it lands. Every other mailbox's cached list is dropped
    /// too, since the same change moves conversations listed there.
    pub(crate) fn request_restream(&mut self) {
        if self.restream.in_flight.is_some() {
            self.restream.owed = true;
            return;
        }
        let drafts = self.find_mailbox_by_kind(MailboxKind::Drafts);
        for (idx, slot) in self.email_cache.iter_mut().enumerate() {
            if Some(idx) != drafts {
                *slot = None;
            }
        }
        self.reload_current_mailbox();
    }

    /// A mailbox load of `generation` arrived, applied or dropped: the stream
    /// in flight is done, and the owed one starts if a delta came meanwhile.
    pub(crate) fn restream_landed(&mut self, generation: u64) {
        if self.restream.in_flight != Some(generation) {
            return;
        }
        self.restream.in_flight = None;
        if std::mem::take(&mut self.restream.owed) && self.conversation_mode() {
            self.request_restream();
        }
    }

    /// Draw the members of the conversation under the cursor, read through
    /// `message.thread` with the listed mailbox preferred and its drafts
    /// included, and keep the cursor on the header (#0142).
    ///
    /// A conversation with nothing to show beyond its header, or one already
    /// expanded, is left as it is and answers `false`.
    pub(crate) fn expand_conversation(&mut self) -> bool {
        let Some(at) = self.cursor_header_index() else {
            return false;
        };
        let (thread_id, latest) = {
            let entry = &self.emails[at];
            let Some(header) = entry.header() else {
                return false;
            };
            if header.expanded || !header.expandable() {
                return false;
            }
            let Some(latest) = entry.msg else {
                return false;
            };
            (header.thread_id.clone(), latest)
        };
        let account = self.account_config.name.clone();
        let mailbox = self.current_local_mailbox_key().unwrap_or_default();
        let members = match self.queries() {
            Some(queries) => super::queries::conversation_members(
                queries, &account, &mailbox, &thread_id, latest,
            ),
            None => Err(anyhow::anyhow!("there is no daemon session to ask")),
        };
        let members = match members {
            Ok(members) => members,
            Err(e) => {
                self.set_status(format!("Could not load the conversation: {e:#}"));
                return false;
            }
        };
        self.with_emails_mut(|entries| {
            if let Some(ConvRole::Header(header)) = &mut entries[at].conv {
                header.expanded = true;
            }
            entries.splice(at + 1..at + 1, members);
        });
        self.relist_on(CursorAnchor::Header(thread_id));
        true
    }

    /// Fold the conversation under the cursor, from its header or any of its
    /// members, and put the cursor on the header (#0142).
    pub(crate) fn collapse_conversation(&mut self) -> bool {
        let Some(at) = self.cursor_header_index() else {
            return false;
        };
        let Some(thread_id) = self.emails[at]
            .header()
            .filter(|h| h.expanded)
            .map(|h| h.thread_id.clone())
        else {
            return false;
        };
        self.with_emails_mut(|entries| {
            if let Some(ConvRole::Header(header)) = &mut entries[at].conv {
                header.expanded = false;
            }
            let end = entries[at + 1..]
                .iter()
                .position(|e| e.member_mailbox().is_none())
                .map_or(entries.len(), |n| at + 1 + n);
            entries.drain(at + 1..end);
        });
        // A selected member that left the screen leaves the selection, unless
        // a header on screen still stands for it, as the folded one does for
        // its members here and any other collapsed header for its own.
        let live = live_keys(&self.emails);
        self.selection.retain(|key| live.contains(key));
        self.relist_on(CursorAnchor::Header(thread_id));
        true
    }

    /// The index in `emails` of the header of the conversation under the
    /// cursor, from the header itself or from any of its members.
    fn cursor_header_index(&self) -> Option<usize> {
        let mut at = *self.visible.get(self.list_index)?;
        loop {
            let entry = self.emails.get(at)?;
            if entry.header().is_some() {
                return Some(at);
            }
            entry.member_mailbox()?;
            at = at.checked_sub(1)?;
        }
    }

    /// The expanded conversation the cursor stands in, on its header or on
    /// one of its members, for the reader's conversation card (PERSO-429):
    /// the header, the member rows oldest first, and which of them is open,
    /// the cursor's member or, on the header, the member that is the
    /// header's own message (the newest when none is). `None` on any other
    /// row and on a collapsed header, whose members are not loaded.
    pub(crate) fn open_conversation(&self) -> Option<(&ConvHeader, Vec<&EmailEntry>, usize)> {
        let cursor = *self.visible.get(self.list_index)?;
        let at = self.cursor_header_index()?;
        let header_row = self.emails.get(at)?;
        let header = header_row.header().filter(|h| h.expanded)?;
        let mut members: Vec<(usize, &EmailEntry)> = self
            .emails
            .iter()
            .enumerate()
            .skip(at + 1)
            .take_while(|(_, e)| {
                e.member_mailbox().is_some() && e.thread_id() == Some(&header.thread_id)
            })
            .collect();
        if members.is_empty() {
            return None;
        }
        // The list holds them newest first; the card reads them in order.
        members.reverse();
        let open = members
            .iter()
            .position(|&(i, _)| i == cursor)
            .or_else(|| {
                members
                    .iter()
                    .position(|(_, e)| e.msg.is_some() && e.msg == header_row.msg)
            })
            .unwrap_or(members.len() - 1);
        Some((header, members.into_iter().map(|(_, e)| e).collect(), open))
    }

    /// Rebuild the view after the list changed shape and put the cursor back
    /// on `anchor`.
    fn relist_on(&mut self, anchor: CursorAnchor) {
        let fallback = self.list_index;
        self.rebuild_visible();
        self.restore_cursor(Some(anchor), fallback);
        self.headers_scroll = 0;
        self.preview_scroll = 0;
    }

    /// The label the list prints for a member's mailbox: the sidebar's, so an
    /// extra mailbox reads as the user named it.
    pub fn mailbox_label(&self, mailbox: &str) -> String {
        self.mailboxes
            .iter()
            .find(|mb| mailbox_key(mb) == mailbox)
            .map(|mb| mb.label.clone())
            .unwrap_or_else(|| mailbox.to_string())
    }

    /// The sidebar's icon for a member's mailbox, empty for one the sidebar
    /// does not list.
    pub fn mailbox_icon(&self, mailbox: &str) -> &'static str {
        self.mailboxes
            .iter()
            .find(|mb| mailbox_key(mb) == mailbox)
            .map_or("", |mb| mb.icon)
    }

    /// Whether the cursor row is a draft the Drafts actions apply to: a row of
    /// the Drafts mailbox, or a draft member of an expanded conversation.
    pub fn cursor_is_draft_row(&self) -> bool {
        self.active_kind() == MailboxKind::Drafts
            || self
                .selected_email()
                .is_some_and(|e| e.draft_id.is_some() && e.member_mailbox().is_some())
    }

    /// Queue the mark-read that an explicit open owes (#0110).
    ///
    /// The trigger is the user saying "I am reading this": `Enter` / `e`, and a
    /// focus move into the body pane. Merely showing a row in the preview is
    /// not, which is the whole reversal of #0087: `j` / `k` with the preview
    /// following marks nothing.
    ///
    /// The key handler cannot open a store, so this pushes [`Action::MarkAsRead`]
    /// and `actions.rs` performs the mutation through the same `set_read_flag`
    /// path the manual `u` toggle uses (#0039). Nothing is queued for a Drafts
    /// row (no `messages` row behind it), a non-message entry, an already-read
    /// row, or a cursor outside the mail view, so a redundant action never
    /// reaches the queue and the mark happens exactly once per open.
    ///
    /// The action carries the resolved [`MessageRef`], not an instruction to
    /// look at the cursor later: with the #0108 drain, a `Tab` and a following
    /// `J` are applied in one batch and the queue is drained after both, so a
    /// cursor-resolved mark would write the row the cursor ended on.
    pub(crate) fn queue_mark_open_read(&mut self) {
        if self.view != View::Mail {
            return;
        }
        let Some(email) = self.selected_email() else {
            return;
        };
        // A draft row carries no `MessageRef`, so it can never be marked read.
        let Some(msg) = email.msg else {
            return;
        };
        // Reading a header reads its `latest`, which may be read while the
        // conversation is not.
        let read = email.header().map_or(email.read, |h| h.latest_read);
        if read {
            return;
        }
        self.push_action(Action::MarkAsRead(msg));
    }

    /// Iterate the entries of the current (filtered) view in display
    /// order. Position `i` in this iterator corresponds to `list_index
    /// == i`.
    pub fn visible_emails(&self) -> impl Iterator<Item = &EmailEntry> {
        self.visible.iter().filter_map(|&i| self.emails.get(i))
    }

    /// Capture the cursor's stable identity before a list rebuild.
    ///
    /// `list_index` is a bare position into `visible`, so any rebuild that
    /// re-sorts or grows the entry list silently moves the cursor to a
    /// different email (a draft approved at the top of Drafts, new inbox
    /// mail shifting everything down, a sent draft leaving the list). We
    /// anchor on what names the row ([`CursorAnchor`]) and restore with
    /// `restore_cursor`; an entry nothing names falls back to the index.
    pub(crate) fn cursor_anchor(&self) -> Option<CursorAnchor> {
        self.selected_email().and_then(CursorAnchor::of)
    }

    /// Restore the cursor to `anchor` after `visible` was rebuilt. Falls
    /// back to the clamped `fallback` index when the anchored email is
    /// gone (archived, deleted, filtered out, moved to another mailbox).
    pub(crate) fn restore_cursor(&mut self, anchor: Option<CursorAnchor>, fallback: usize) {
        if self.visible.is_empty() {
            self.list_index = 0;
            return;
        }
        if let Some(anchor) = anchor {
            if let Some(pos) = self
                .visible
                .iter()
                .position(|&i| self.emails.get(i).is_some_and(|e| anchor.matches(e)))
            {
                self.list_index = pos;
                return;
            }
        }
        self.list_index = fallback.min(self.visible.len() - 1);
    }

    /// Recompute `visible` from scratch: apply the active search query
    /// to the full entry list. Must be called after every reassignment
    /// or structural mutation of `self.emails` so the view never holds
    /// dangling indices.
    pub fn rebuild_visible(&mut self) {
        self.visible = keys::filter_visible(&self.emails, &self.search_query);
        self.apply_flagged_filter();
    }

    /// Drop everything unflagged from `visible` when the flagged view is on
    /// (#0079), and everything without a note when the noted view is
    /// (PERSO-315).
    ///
    /// Applied after the search filter rather than inside it, because the two
    /// are independent narrowings of the same list and every path that rebuilds
    /// `visible` has to end in the same intersection.
    ///
    /// In a conversation list the flag is the header's (any member here is
    /// flagged), and an expanded member is shown exactly when its header is,
    /// whichever narrowing ran: the members are the conversation's, not hits
    /// of their own (#0142).
    pub(crate) fn apply_flagged_filter(&mut self) {
        let emails = Arc::clone(&self.emails);
        if self.flagged_only {
            self.visible.retain(|&i| {
                emails
                    .get(i)
                    .is_some_and(|e| e.flagged || e.member_mailbox().is_some())
            });
        }
        if self.noted_only {
            self.visible.retain(|&i| {
                emails
                    .get(i)
                    .is_some_and(|e| e.note.is_some() || e.member_mailbox().is_some())
            });
        }
        if emails.iter().any(|e| e.conv.is_some()) {
            self.visible = members_follow_headers(&emails, &self.visible);
        }
    }

    // ---------------------------------------------------------------
    // Lazy bodies (#0038 scope item 5)
    // ---------------------------------------------------------------

    /// What the preview memo must answer to right now: the cursor's entry
    /// under the active account and the current list generation. `None` when
    /// nothing is selected, or when the selected entry has no name at all (a
    /// server-search hit that resolved to no local row, which carries its own
    /// body).
    fn preview_body_key(&self) -> Option<BodyKey> {
        Some((
            self.active_account,
            self.selected_email()?.key()?,
            self.mailbox_load_generation,
        ))
    }

    /// Refresh the preview body memo when the cursor, the account or the list
    /// generation moved under it.
    ///
    /// Called from [`crate::ui::prepare`], the step before a frame, never
    /// from the draw. A frame on an unchanged selection does no work at all.
    ///
    /// The two arms are the two things a row can be. A received message's
    /// body is sent for as one `message.get` capped at
    /// [`PREVIEW_BODY_LIMIT`] (the whole body when the reader is focused) and
    /// lands through [`Self::take_preview_answers`]; this returns without
    /// waiting. A draft's is the markdown in the file the index points at,
    /// read straight through and handed to the same wrapper the message body
    /// goes through, so the pane renders both the same way.
    pub fn refresh_preview_body(&mut self) {
        // A parse-skipped draft (#0080) has no body to load: it is the file
        // the index could not read. The preview shows the filename and the
        // one-line parse error instead, so the pane says why the row is an
        // error rather than sitting blank. Its `key()` is `None`, so this is
        // handled before the memo, refreshing the cheap string each frame.
        if let Some(skip) = self.selected_email().and_then(|e| e.skip.clone()) {
            let text = format!(
                "This draft could not be parsed, so it is not listed.\n\n{}\n\nParse error:\n{}\n\nPress e to open the raw file in $EDITOR and fix its frontmatter.",
                skip.path,
                skip.error,
            );
            self.preview_body.fill(None, text);
            return;
        }
        let key = self.preview_body_key();
        let full = self.preview_reads_whole_body();
        if self.preview_body.holds(&key) && !(full && self.preview_body.truncated()) {
            return;
        }
        let Some(wanted) = key.clone() else {
            self.preview_body.fill(None, String::new());
            return;
        };
        // A draft and a row with no session to ask show at once, whatever
        // read is on its way: that read's answer is for another key and is
        // dropped when it lands. A draft is a small file the daemon names and
        // this side reads; its `draft.path` call still queues behind a read
        // the session is serving.
        //
        // The span on each arm times the query, not the refresh, so that the
        // log counts reads, not frames -- a memo hit returns above and emits
        // nothing, so a cursor move produces exactly one `[TIMING]
        // tui_preview_query` start/done pair (#0118 P0-U5); for a message the
        // pair closes when the answer comes back.
        let msg = match &wanted.1 {
            EntryKey::Draft(id) => {
                let _span = preview_query_span(self.preview_span_label(&wanted.1));
                let text = self.draft_body(id).unwrap_or_default();
                self.preview_body.fill(key, text);
                return;
            }
            EntryKey::Msg(msg) => *msg,
        };
        let Some(session) = self.session.as_ref() else {
            log::warn!("[queries] no daemon session: {msg} has no body to preview");
            self.preview_body.fill(key, String::new());
            return;
        };
        // A message read on its way is waited for, whichever row it is for:
        // the session answers in order, so a second read would only queue
        // behind it, and once it lands the step before the next frame asks
        // for whatever the cursor is on by then. A held key thus reads the
        // row it stops on, not every row it passes.
        if self.preview_body.in_flight().is_some() {
            if !self.preview_body.shows_row_of(&wanted) {
                self.preview_body.fill(None, String::new());
            }
            return;
        }
        let span = preview_query_span(self.preview_span_label(&wanted.1));
        // Leaving the row blanks the pane until its own body lands, so the
        // body of the row before is never shown under this one; a re-read of
        // the same row keeps its text meanwhile.
        if !self.preview_body.shows_row_of(&wanted) {
            self.preview_body.fill(None, String::new());
        }
        // An expanded conversation member's thread row carries no recipients,
        // so its body read keeps the ones its `message.get` answers for the
        // headers pane (PERSO-146).
        let member = self
            .selected_email()
            .is_some_and(|e| e.member_mailbox().is_some() && e.msg.is_some());
        let account = self.account_config.name.clone();
        // A noted row the band has not read yet asks its note in this same
        // read, so opening it costs one request rather than three (D4).
        let note_key = self.preview_note_to_ask();
        self.preview_note.ask(note_key.clone());
        let params = mp_client::queries::MessagePreview::params(
            &account,
            msg.row_id(),
            (!full).then_some(PREVIEW_BODY_LIMIT),
            note_key.is_some(),
        );
        let answers = self.preview_answers.0.clone();
        let answer_key = wanted.clone();
        session.dispatch("message.get", params, move |answer| {
            let _span = span;
            let preview = answer
                .map(|answer| mp_client::queries::MessagePreview::from_answer(&answer))
                .map_err(|e| log::warn!("[queries] {msg} of {account} has no body to preview: {e}"))
                .ok();
            let _ = answers.send(PreviewAnswer {
                key: answer_key,
                member,
                note_key,
                preview,
            });
        });
        self.preview_body.sent(wanted, full);
    }

    /// The `[TIMING] tui_preview_query` label of a preview read: the mailbox
    /// and the row it reads.
    fn preview_span_label(&self, entry: &EntryKey) -> String {
        format!(
            "{}/{}",
            self.current_local_mailbox_key()
                .unwrap_or_else(|| self.active_server_mailbox()),
            match entry {
                EntryKey::Msg(msg) => msg.to_string(),
                EntryKey::Draft(id) => format!("draft {id}"),
            }
        )
    }

    /// Whether the preview must read the whole body rather than its head:
    /// the reader is focused or zoomed, which scrolls to the end.
    fn preview_reads_whole_body(&self) -> bool {
        self.focus == Focus::Preview || self.zoomed_pane() == Some(Focus::Preview)
    }

    /// Land the preview reads that have come back: an answer for the row
    /// under the cursor fills the pane, one for a row the cursor has left (or
    /// an older list generation) is dropped. `true` when any came back, so
    /// the loop paints and the step before the frame reads what is now
    /// wanted.
    pub fn take_preview_answers(&mut self) -> bool {
        let mut any = false;
        while let Ok(answer) = self.preview_answers.1.try_recv() {
            any = true;
            self.preview_body.answered();
            self.land_preview_note(answer.note_key, answer.preview.as_ref());
            let key = self.preview_body_key();
            if key.as_ref() != Some(&answer.key) {
                continue;
            }
            let preview = answer.preview.unwrap_or_default();
            let recipients = answer.member.then(|| MemberRecipients {
                to: first_recipient_name(preview.to.as_deref().unwrap_or_default()),
                cc: preview.cc.clone(),
            });
            let text = preview.reading_text().unwrap_or_default();
            self.preview_body
                .land(key, text, recipients, preview.truncated);
        }
        // The conversation position read beside the body lands here too.
        self.take_thread_answers() || any
    }

    /// Whether a preview read (the body or the conversation position) is on
    /// its way, which the loop waits on with a short poll so its answer is
    /// painted at once.
    pub fn preview_pending(&self) -> bool {
        self.preview_body.in_flight().is_some() || self.thread_position_pending()
    }

    /// Bring the preview up to date and wait for its read to land, for tests
    /// and the bench, which look at the pane right after a step.
    #[cfg(any(test, feature = "test-support"))]
    pub fn settle_preview(&mut self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            self.take_preview_answers();
            self.refresh_preview_body();
            self.refresh_thread_position();
            if !self.preview_pending() {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the preview read never came back"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    /// Refresh the preview invite memo, reading and parsing one ics blob when
    /// the cursor, the account or the list generation moved under it.
    ///
    /// Runs beside [`Self::refresh_preview_body`] at the top of the render
    /// pass, and does nothing at all for the common case of a message that is
    /// not an invite: the flag on the row answers that without a blob read.
    pub fn refresh_preview_invite(&mut self) {
        let key = self.preview_body_key();
        if self.preview_invite.holds(&key) {
            return;
        }
        let is_invite = self.selected_email().is_some_and(|e| e.is_invite);
        let event = match (&key, is_invite) {
            (Some((_, EntryKey::Msg(msg), _)), true) => self.load_message_invite(*msg),
            // A draft carries no ics blob, so the card has nothing to show.
            _ => None,
        };
        self.preview_invite.fill(key, event);
    }

    /// Refresh the attachment memo behind the reader's chips (PERSO-429),
    /// with one `message.attachments` when the cursor, the account or the
    /// list generation moved under it.
    ///
    /// Runs beside [`Self::refresh_preview_invite`] and, like it, costs
    /// nothing for a row whose flag says it has no attachments. A draft's
    /// attachments are not listed by the daemon, so it keeps the chip
    /// without a name.
    pub fn refresh_preview_attachments(&mut self) {
        let key = self.preview_body_key();
        if self.preview_attachments.holds(&key) {
            return;
        }
        let has_attachments = self.selected_email().is_some_and(|e| e.has_attachments);
        let attachments = match (&key, has_attachments) {
            (Some((_, EntryKey::Msg(msg), _)), true) => self.load_message_attachments(*msg),
            _ => None,
        };
        self.preview_attachments.fill(key, attachments);
    }

    /// The attachments of one message as `message.attachments` lists them,
    /// the inline images left out: they show in the body, not as chips.
    /// `None` when there is no daemon or the read failed.
    fn load_message_attachments(
        &self,
        msg: MessageRef,
    ) -> Option<Vec<mp_protocol::attachment::MessageAttachment>> {
        let account = self.account_config.name.clone();
        let queries = self.queries()?;
        let params = serde_json::json!({"account": account, "row_id": msg.row_id()});
        match mp_client::queries::message_attachments(queries, params) {
            Ok(listing) => Some(
                listing
                    .attachments
                    .into_iter()
                    .filter(|a| !a.inline)
                    .collect(),
            ),
            Err(e) => {
                log::warn!("[queries] listing the attachments of {msg} of {account}: {e:#}");
                None
            }
        }
    }

    /// Parse one message's ics blob into the event the card renders, with the
    /// store's REPLY rows folded in so the card and the agenda agree.
    ///
    /// `None` when the row is gone, carries no iMIP payload, or the payload
    /// does not parse; the preview then shows no card, which is what a
    /// non-invite looks like.
    pub fn load_message_invite(&self, msg: MessageRef) -> Option<mp_core::types::EventFrontmatter> {
        let account = self.account_config.name.clone();
        let queries = self.queries()?;
        super::queries::message_invite(queries, &account, msg).unwrap_or_else(|e| {
            log::warn!("[queries] decoding the invitation on {msg} of {account}: {e:#}");
            None
        })
    }

    /// [`Self::load_message_invite`] with the server event the invitation
    /// names (PERSO-200), which is what the respond overlay answers.
    pub fn load_message_invite_card(
        &self,
        msg: MessageRef,
    ) -> Option<mp_client::queries::InviteCard> {
        let account = self.account_config.name.clone();
        let queries = self.queries()?;
        super::queries::message_invite_card(queries, &account, msg).unwrap_or_else(|e| {
            log::warn!("[queries] decoding the invitation on {msg} of {account}: {e:#}");
            None
        })
    }

    /// The raw `invite.ics` bytes of one message, for the RSVP reply builder.
    pub fn load_message_ics(&self, msg: MessageRef) -> Option<Vec<u8>> {
        let account = self.account_config.name.clone();
        let queries = self.queries()?;
        super::queries::message_ics(queries, &account, msg).unwrap_or_else(|e| {
            log::warn!("[queries] decoding the ics of {msg} of {account}: {e:#}");
            None
        })
    }

    /// The recipients of the selected conversation member, when the preview
    /// memo read them for the current selection (PERSO-146).
    pub(crate) fn member_recipients(&self) -> Option<&MemberRecipients> {
        self.preview_body.recipients(&self.preview_body_key())
    }

    /// The daemon session as a query source, or `None` for an `App` that has
    /// none: a wedged `Session::connect` (P5-U2) and every unit test.
    pub(crate) fn queries(&self) -> Option<&dyn super::queries::Queries> {
        self.session
            .as_ref()
            .map(|session| session as &dyn super::queries::Queries)
    }

    /// Read one draft's body for the preview memo.
    ///
    /// One `draft.path` on the session the `App` holds, and the file it names
    /// parsed here: see [`super::queries::draft_body`] for why the body does
    /// not travel. An `App` with no session previews nothing, and the
    /// store-backed read it used to fall back to is the oracle the contract
    /// test compares against (#0126, P5-U10e).
    pub fn draft_body(&self, id: &str) -> Option<String> {
        let account = self.account_config.name.clone();
        let queries = self.queries()?;
        super::queries::draft_body(queries, &account, id).unwrap_or_else(|e| {
            log::warn!("[queries] previewing the draft {id} of {account}: {e:#}");
            None
        })
    }

    /// Park `text` as the preview body of the current selection, exactly as a
    /// load would have left it.
    ///
    /// The frozen fixtures (golden frames, unit tests) have no store, so they
    /// prime the memo the same way they hand-build the rows.
    #[cfg(any(test, feature = "test-support"))]
    pub fn prime_preview_body(&mut self, text: impl Into<String>) {
        let key = self.preview_body_key();
        self.preview_body.fill(key, text.into());
    }

    /// Park `event` as the preview invite of the current selection, exactly as
    /// a load would have left it, for fixtures that have no store.
    #[cfg(any(test, feature = "test-support"))]
    pub fn prime_preview_invite(&mut self, event: mp_core::types::EventFrontmatter) {
        let key = self.preview_body_key();
        self.preview_invite.fill(key, Some(event));
    }

    /// Park `attachments` as the attachment list of the current selection,
    /// exactly as a load would have left it, for fixtures that have no store.
    #[cfg(any(test, feature = "test-support"))]
    pub fn prime_preview_attachments(
        &mut self,
        attachments: Vec<mp_protocol::attachment::MessageAttachment>,
    ) {
        let key = self.preview_body_key();
        self.preview_attachments.fill(key, Some(attachments));
    }

    /// Run a mutation against the full entry list of the active mailbox,
    /// keeping the cache slot in sync (P2 mutation strategy).
    ///
    /// The cache slot's strong reference is released first, so when the
    /// slot and `self.emails` share the allocation (the normal case)
    /// `Arc::make_mut` mutates in place instead of deep-cloning the
    /// whole Vec. A deep clone only happens when another strong ref
    /// still shares the allocation (e.g. the mirrored
    /// `AccountState::email_cache` from the last account switch) -- at
    /// most once per such sharing. If the slot was `None` (invalidated /
    /// load in flight) it stays `None`, matching the old semantics of
    /// skipping the cache update.
    pub(crate) fn with_emails_mut<R>(&mut self, f: impl FnOnce(&mut Vec<EmailEntry>) -> R) -> R {
        let slot_populated = self
            .email_cache
            .get(self.active_mailbox)
            .is_some_and(|c| c.is_some());
        if slot_populated {
            if let Some(slot) = self.email_cache.get_mut(self.active_mailbox) {
                *slot = None;
            }
        }
        let r = f(Arc::make_mut(&mut self.emails));
        if slot_populated {
            if let Some(slot) = self.email_cache.get_mut(self.active_mailbox) {
                *slot = Some(Arc::clone(&self.emails));
            }
        }
        r
    }

    /// Optimistically set the read flag of one entry (by message ref) in
    /// both the in-memory list and the cache slot. No-op if the message is
    /// not in the active mailbox's list.
    #[cfg(test)]
    pub(crate) fn set_email_read(&mut self, msg: MessageRef, read: bool) {
        self.set_rows_read(&[msg], read);
    }

    /// Optimistically set the read flag of `msgs`, conversation rows included
    /// (#0142): a member row takes it as a flat row does, and a header whose
    /// members are all in `msgs` becomes the read or unread conversation
    /// marking the row is, while one only some of whose members moved
    /// follows its `latest`. The re-stream the mutation's deltas owe confirms
    /// it either way.
    pub(crate) fn set_rows_read(&mut self, msgs: &[MessageRef], read: bool) {
        let set: HashSet<MessageRef> = msgs.iter().copied().collect();
        self.with_emails_mut(|entries| {
            for e in entries.iter_mut() {
                let hit = e.msg.is_some_and(|m| set.contains(&m));
                match &mut e.conv {
                    Some(ConvRole::Header(header)) => {
                        if !header.member_ids.is_empty()
                            && header.member_ids.iter().all(|m| set.contains(m))
                        {
                            header.unread = if read { 0 } else { header.unread.max(1) };
                            header.latest_read = read;
                        } else if hit && header.latest_read != read {
                            header.latest_read = read;
                            header.unread = if read {
                                header.unread.saturating_sub(1)
                            } else {
                                header.unread + 1
                            };
                        }
                        e.read = header.unread == 0;
                    }
                    _ if hit => e.read = read,
                    _ => {}
                }
            }
        });
    }

    /// Optimistically set the `\Flagged` star of `msgs` in both the in-memory
    /// list and the cache slot (#0007). A header is flagged when any of its
    /// members here is, so a star set on one sets it, and only a clear of
    /// every member clears it (#0142).
    pub(crate) fn set_rows_flagged(&mut self, msgs: &[MessageRef], flagged: bool) {
        let set: HashSet<MessageRef> = msgs.iter().copied().collect();
        self.with_emails_mut(|entries| {
            for e in entries.iter_mut() {
                let hit = e.msg.is_some_and(|m| set.contains(&m));
                match &e.conv {
                    Some(ConvRole::Header(header)) => {
                        let all = !header.member_ids.is_empty()
                            && header.member_ids.iter().all(|m| set.contains(m));
                        let any = header.member_ids.iter().any(|m| set.contains(m)) || hit;
                        if all || (flagged && any) {
                            e.flagged = flagged;
                        }
                    }
                    _ if hit => e.flagged = flagged,
                    _ => {}
                }
            }
        });
    }

    /// The `MessageRef` of the cursor email, when it has a store row.
    pub fn selected_email_ref(&self) -> Option<MessageRef> {
        self.selected_email().and_then(|e| e.msg)
    }

    /// Whether this list entry is in the multi-select set (#0052).
    ///
    /// Asked once per rendered row, so the received case is a hash lookup and
    /// only a draft pays a scan of the (small) selection, rather than every
    /// row paying an allocation to build the key it would look up.
    pub fn is_selected(&self, email: &EmailEntry) -> bool {
        match (email.msg, email.draft_id.as_deref()) {
            (Some(msg), _) => self.selection.contains(&EntryKey::Msg(msg)),
            (None, Some(id)) => self.selection.iter().any(|k| k.draft() == Some(id)),
            (None, None) => false,
        }
    }

    /// Whether this row is a draft being sent (PERSO-442): a send this window
    /// started carries it and has not settled, or a hold of any window names
    /// it while it counts down. A hold names only the first draft of a
    /// `send.approved` batch, which is why this window's own sends are not
    /// read off the holds.
    pub fn is_sending(&self, email: &EmailEntry) -> bool {
        let Some(id) = email.draft_id.as_deref() else {
            return false;
        };
        let account = self.account_config.name.as_str();
        self.events.sends_draft(account, id)
            || self
                .holds
                .iter()
                .any(|hold| hold.account == account && hold.draft_id == id)
    }

    /// Drop every selection key the freshly loaded list no longer holds.
    ///
    /// The mutation paths scrub the ids they free themselves
    /// ([`Self::remove_selected_from_list`] and its batch twin); this covers
    /// the writes this application did not make, which is how a draft leaves:
    /// a file deleted behind the TUI's back disappears from the index at the
    /// next poll, and its id must not linger in the set as a member the batch
    /// would then count as a failure.
    pub(crate) fn scrub_selection(&mut self) {
        if self.selection.is_empty() {
            return;
        }
        let live = live_keys(&self.emails);
        self.selection.retain(|key| live.contains(key));
    }

    pub fn remove_selected_from_list(&mut self) -> Option<MessageRef> {
        let msg = self.selected_email()?.msg?;
        let fallback = self.list_index;
        let gone = HashSet::from([msg]);
        self.with_emails_mut(|entries| retain_surviving(entries, &gone));
        // A removed row's id must not survive in the selection: a delete frees
        // it, and a re-ingest of the same message mints a new one, so a held
        // reference would either miss or, worse, name a different message.
        self.selection.remove(&EntryKey::Msg(msg));
        self.invalidate_pending_mailbox_loads();

        // Underlying indices shifted -- recompute the view, then park the
        // cursor on the row that took the removed one's place (the "next
        // row" behaviour), clamped to the shortened view. The removed
        // email is gone by definition, so there is nothing to anchor on.
        self.rebuild_visible();
        self.restore_cursor(None, fallback);

        self.sync_listed_count(self.active_mailbox);

        self.headers_scroll = 0;
        self.preview_scroll = 0;

        Some(msg)
    }

    pub fn remove_selected_from_list_batch(
        &mut self,
        msgs: &HashSet<MessageRef>,
    ) -> Vec<MessageRef> {
        let removed: Vec<MessageRef> = self
            .emails
            .iter()
            .filter_map(|e| e.msg)
            .filter(|m| msgs.contains(m))
            .collect();

        // The cursor's own row may or may not be part of the batch. Anchor
        // on it when it survives; otherwise fall back to the number of
        // surviving rows ABOVE the old cursor, so removing rows above it
        // does not drag the cursor down the list.
        let anchor = self
            .cursor_anchor()
            .filter(|a| !matches!(a, CursorAnchor::Row(EntryKey::Msg(m)) if msgs.contains(m)));
        let fallback = self
            .visible_emails()
            .take(self.list_index)
            .filter(|e| !e.msg.is_some_and(|m| msgs.contains(&m)))
            .count();

        self.with_emails_mut(|entries| retain_surviving(entries, msgs));
        // See `remove_selected_from_list`: the ids are dead, so nothing may
        // keep holding them.
        self.selection
            .retain(|key| !key.msg().is_some_and(|m| msgs.contains(&m)));
        self.invalidate_pending_mailbox_loads();

        self.rebuild_visible();
        self.restore_cursor(anchor, fallback);

        self.sync_listed_count(self.active_mailbox);

        self.headers_scroll = 0;
        self.preview_scroll = 0;

        removed
    }

    /// Set mailbox `idx`'s sidebar count to the messages of the list on
    /// screen.
    ///
    /// A flat list is one row per message. A conversation list is one row per
    /// conversation and the sidebar counts messages (#0142), so its count is
    /// the headers' `member_ids`, which are every row of the conversation in
    /// the listed mailbox: their sum is the flat list's length, and the
    /// expanded members, which may live elsewhere, are not counted again
    /// (PERSO-146).
    pub(crate) fn sync_listed_count(&mut self, idx: usize) {
        let grouped = self.emails.iter().any(|e| e.conv.is_some());
        let listed = if grouped {
            self.emails
                .iter()
                .filter_map(EmailEntry::header)
                .map(|h| h.member_ids.len().max(1))
                .sum()
        } else {
            self.emails.len()
        };
        if let Some(count) = self.mailbox_counts.get_mut(idx) {
            *count = listed;
        }
    }

    /// Surface a persistent error that requires explicit dismissal.
    ///
    /// When no overlay is open this sets `Overlay::Error` directly, as
    /// before. When another overlay is already active (this is reachable
    /// from background results in `bg.rs`, which run regardless of overlay
    /// state), clobbering it would destroy the overlay's unsaved state and,
    /// for the compose wizard, leave `focus == Focus::ComposeWizard` while
    /// `overlay == None` -- a state that panics on the next keystroke
    /// (`keys.rs` `unreachable!()`). Instead we keep the overlay, show an
    /// immediate status-line notice with the error's first line, and stash
    /// the full error in `pending_error`; it is promoted to `Overlay::Error`
    /// the moment the active overlay closes (`promote_pending_error`).
    pub fn set_persistent_error(&mut self, msg: String) {
        if self.overlay.is_active() {
            // Short, single-line notice so the failure is not invisible
            // while the overlay stays open. The full multi-line message is
            // preserved for the promoted error overlay.
            let notice = msg.lines().next().unwrap_or(&msg).to_string();
            self.set_status_level(notice, StatusLevel::Error);
            self.pending_error = Some(PersistentError { message: msg });
        } else {
            self.overlay = Overlay::Error(PersistentError { message: msg });
        }
    }

    /// Promote a `pending_error` (queued by `set_persistent_error` while an
    /// overlay was open) to a real `Overlay::Error`, but only once the
    /// overlay has actually closed to `Overlay::None`. Callers invoke this
    /// at every overlay-close site (via `close_overlay`, or directly after a
    /// consume-and-close `mem::replace`). Guarding on `Overlay::None` keeps
    /// the error from firing during an overlay->overlay handoff (e.g. the
    /// attachment picker -> dir picker transition), which momentarily takes
    /// the source overlay before opening the next one.
    pub fn promote_pending_error(&mut self) {
        if matches!(self.overlay, Overlay::None) {
            if let Some(err) = self.pending_error.take() {
                self.overlay = Overlay::Error(err);
            }
        }
    }

    // ---------------------------------------------------------------
    // Overlay accessors (#0032)
    //
    // Typed borrows into the single `overlay` field, so handlers and
    // renderers keep their original shape (`if let Some(picker) = ...`).
    // Returns `None` when a different overlay (or none) is active.
    // ---------------------------------------------------------------

    pub fn compose_wizard(&self) -> Option<&ComposeWizard> {
        match &self.overlay {
            Overlay::Compose(w) => Some(w),
            _ => None,
        }
    }

    pub fn compose_wizard_mut(&mut self) -> Option<&mut ComposeWizard> {
        match &mut self.overlay {
            Overlay::Compose(w) => Some(w),
            _ => None,
        }
    }

    pub fn attachment_picker_mut(&mut self) -> Option<&mut AttachmentPicker> {
        match &mut self.overlay {
            Overlay::Attachment(p) => Some(p),
            _ => None,
        }
    }

    pub fn dir_picker_mut(&mut self) -> Option<&mut DirPicker> {
        match &mut self.overlay {
            Overlay::Dir(p) => Some(p),
            _ => None,
        }
    }

    pub fn mailbox_picker_mut(&mut self) -> Option<&mut MailboxPicker> {
        match &mut self.overlay {
            Overlay::Mailbox(p) => Some(p),
            _ => None,
        }
    }

    pub fn signatures_overlay_mut(&mut self) -> Option<&mut SignaturesOverlay> {
        match &mut self.overlay {
            Overlay::Signatures(o) => Some(o),
            _ => None,
        }
    }

    /// One call the UI thread waits for on the session (a `signature.*` or a
    /// `sender.*`): the answer, or the sentence the daemon refused with
    /// (`no daemon session` for an `App` with none).
    pub(crate) fn daemon_call(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let queries = self
            .queries()
            .ok_or_else(|| "no daemon session".to_string())?;
        queries
            .call(method, params)
            .map_err(|e| match mp_client::session::refusal(&e) {
                Some(refused) => refused.message.clone(),
                None => format!("{e:#}"),
            })
    }

    /// The daemon's `signature.list` for `account`.
    pub(crate) fn signature_listing(
        &self,
        account: &str,
    ) -> Result<mp_protocol::signature::SignatureListing, String> {
        let answer =
            self.daemon_call("signature.list", serde_json::json!({ "account": account }))?;
        serde_json::from_value(answer).map_err(|e| format!("reading signature.list: {e}"))
    }

    /// Ask the daemon for the open signatures overlay's listing and apply it,
    /// after the overlay's own change, an `$EDITOR` round trip, or another
    /// client's (`signature.changed`, `signature.removed`).
    pub fn refresh_signatures_overlay(&mut self) {
        let Some(account) = self.signatures_overlay_mut().map(|o| o.account.clone()) else {
            return;
        };
        match self.signature_listing(&account) {
            Ok(listing) => {
                if let Some(overlay) = self.signatures_overlay_mut() {
                    overlay.apply(listing);
                }
            }
            Err(e) => {
                self.set_status_level(format!("Cannot list signatures: {e}"), StatusLevel::Error)
            }
        }
    }

    pub fn blocked_senders_mut(&mut self) -> Option<&mut BlockedSendersOverlay> {
        match &mut self.overlay {
            Overlay::BlockedSenders(o) => Some(o),
            _ => None,
        }
    }

    /// The daemon's `sender.list`.
    pub(crate) fn blocked_senders(&self) -> Result<Vec<String>, String> {
        let answer = self.daemon_call(
            mp_protocol::sender::METHOD_SENDER_LIST,
            serde_json::json!({}),
        )?;
        serde_json::from_value::<mp_protocol::sender::BlockedSenders>(answer)
            .map(|listed| listed.entries)
            .map_err(|e| format!("reading sender.list: {e}"))
    }

    /// A `sender.blocklist_changed` from any client: an open blocked-senders
    /// overlay takes the list it carries, which is the whole list.
    pub fn apply_blocklist(&mut self, entries: Vec<String>) {
        if let Some(overlay) = self.blocked_senders_mut() {
            overlay.apply(entries);
        }
    }

    pub fn rsvp_overlay_mut(&mut self) -> Option<&mut RsvpOverlay> {
        match &mut self.overlay {
            Overlay::Rsvp(o) => Some(o),
            _ => None,
        }
    }

    /// Dismiss the active overlay, returning to the normal mail view.
    ///
    /// Single-sources overlay-close promotion: after closing, any error
    /// that arrived while the overlay was open (`pending_error`) is promoted
    /// to `Overlay::Error` so background failures are never silently lost.
    pub fn close_overlay(&mut self) {
        self.overlay = Overlay::None;
        self.promote_pending_error();
    }

    pub fn invalidate_cache_idx(&mut self, idx: usize) {
        if let Some(slot) = self.email_cache.get_mut(idx) {
            *slot = None;
        }
    }

    pub fn invalidate_cache_idx_on(&mut self, account_index: usize, mailbox_idx: usize) {
        if let Some(acct) = self.accounts.get_mut(account_index) {
            if let Some(slot) = acct.email_cache.get_mut(mailbox_idx) {
                *slot = None;
            }
        }
    }

    pub fn invalidate_all_caches(&mut self) {
        self.email_cache.fill(None);
    }

    pub fn invalidate_all_caches_on(&mut self, account_index: usize) {
        if let Some(acct) = self.accounts.get_mut(account_index) {
            acct.email_cache.fill(None);
        }
    }

    /// Push an action to the queue.
    pub fn push_action(&mut self, action: Action) {
        self.pending_actions.push_back(action);
    }

    /// Push an action only if no equivalent variant is already queued.
    /// Used for watcher-triggered fetches to avoid duplicates.
    pub fn push_action_dedup(&mut self, action: Action) {
        let dominated = self
            .pending_actions
            .iter()
            .any(|a| std::mem::discriminant(a) == std::mem::discriminant(&action));
        if !dominated {
            self.pending_actions.push_back(action);
        }
    }

    pub fn reload_current_mailbox(&mut self) {
        let am = self.active_mailbox;
        let anchor = self.cursor_anchor();
        let fallback = self.list_index;
        self.invalidate_cache_idx(am);
        self.switch_mailbox(am);

        // The fresh entries arrive asynchronously via
        // `BgResult::MailboxLoaded`; the stale list stays visible
        // meanwhile (same-mailbox reload keeps it, see `switch_mailbox`).
        // Restore the cursor against that stale view so the UI stays
        // valid; the arrival handler re-anchors against the fresh list
        // (its own `cursor_anchor` call reads the cursor we set here) and
        // updates the mailbox count.
        self.restore_cursor(anchor, fallback);
    }

    /// Recount all mailbox sizes with one query (#0038, P5-U4).
    /// Only needed after full sync/reconciliation that moves emails between mailboxes.
    ///
    /// One `mailbox.list` where it was one grouped store query, on the same
    /// thread it always ran on: this is a recount after a sync, not a
    /// per-keystroke read. The same answer carries the sidebar hierarchy, so
    /// a folder a tick discovered (or lost) on the server reaches the sidebar
    /// with the counts that announced it (#0141).
    pub fn recount_all_mailboxes(&mut self) {
        let account = self.account_config.name.clone();
        let answer = match self.queries() {
            Some(queries) => queries
                .call("mailbox.list", super::queries::counts_params(&account))
                .map_err(|e| log::warn!("[queries] recounting the mailboxes of {account}: {e:#}"))
                .ok(),
            None => {
                log::warn!("[queries] no daemon session: the counts of {account} stay zero");
                None
            }
        };
        let counts = match answer {
            Some(answer) => {
                self.adopt_mailbox_rows(&mp_client::queries::decode_mailbox_rows(&answer));
                super::queries::decode_counts(&self.mailboxes, &answer)
            }
            None => super::queries::MailboxCounts::zero(self.mailboxes.len()),
        };
        self.mailbox_counts = counts.totals;
        self.mailbox_unread = counts.unread;
    }

    pub(crate) fn switch_mailbox(&mut self, idx: usize) {
        // A conversation list in flight for the mailbox being left owes it
        // nothing: the next visit lists it afresh.
        if self.active_mailbox != idx {
            self.restream.owed = false;
        }
        let changing = self.active_mailbox != idx;
        self.active_mailbox = idx;
        if changing {
            self.awaited_cursor = None;
            self.selection.clear();
            self.search_query.clear();
        }

        if let Some(cached) = self.email_cache.get(idx).and_then(|c| c.as_ref()) {
            self.emails = Arc::clone(cached);
            self.rebuild_visible();
            self.sync_listed_count(idx);
        } else if let Some(mb) = self.mailboxes.get(idx) {
            // Cache miss: walk the directory off the UI thread (P1 step 2).
            // The entries arrive via `BgResult::MailboxLoaded`; the mailbox
            // count is updated then.
            if changing {
                let label = mb.label.clone();
                // The user expects the NEW mailbox's content -- show an
                // empty list with the existing bg spinner (same loading
                // indication as `BgResult::IndexReady`) rather than the
                // previous mailbox's entries.
                self.emails = Arc::new(Vec::new());
                self.rebuild_visible();
                self.set_status_level(format!("Loading {label}..."), StatusLevel::Progress);
            }
            // else: same-mailbox reload -- keep the stale list (and its
            // view) visible until the fresh entries arrive (no flicker,
            // no empty state).
            self.request_mailbox_load(idx);
        } else {
            self.emails = Arc::new(Vec::new());
            self.rebuild_visible();
        }

        if changing {
            self.list_index = 0;
        }
        // A conversation-overlay jump may have parked a target for this load
        // (#0008). On a cache hit the fresh list is already in place, so put
        // the cursor on it now; on a cache miss the list is empty and this is
        // a no-op, and `BgResult::MailboxLoaded` consumes the target instead.
        self.consume_pending_select();
    }

    /// Put the cursor on [`Self::pending_select`] (or on the row
    /// [`Self::pending_select_selector`] names) when the current list holds
    /// it, clearing the target once it lands (#0008). A no-op when nothing is
    /// pending or the message is not in the visible list yet (a cross-mailbox
    /// jump whose async load has not arrived).
    pub(crate) fn consume_pending_select(&mut self) {
        if let Some(selector) = self.pending_select_selector.clone() {
            if let Some(pos) = self.visible.iter().position(|&i| {
                self.emails
                    .get(i)
                    .is_some_and(|e| Self::row_is_selector(e, &selector))
            }) {
                self.list_index = pos;
                self.headers_scroll = 0;
                self.preview_scroll = 0;
                self.pending_select_selector = None;
            }
        }
        let Some(target) = self.pending_select else {
            return;
        };
        if let Some(pos) = self
            .visible
            .iter()
            .position(|&i| self.emails.get(i).is_some_and(|e| e.msg == Some(target)))
        {
            self.list_index = pos;
            self.headers_scroll = 0;
            self.preview_scroll = 0;
            self.pending_select = None;
        }
    }

    /// Open a specific message by its store row, switching to the mailbox that
    /// holds it when it is not the active one (#0008). Used by the conversation
    /// overlay's Enter jump. `mailbox_id` is the `messages.mailbox` key the
    /// thread listing carried, matched against the sidebar to find its index.
    pub(crate) fn open_message(&mut self, msg: MessageRef, mailbox_id: &str) {
        let idx = self
            .mailboxes
            .iter()
            .position(|mb| mailbox_key(mb) == mailbox_id);
        let Some(idx) = idx else {
            self.set_status(format!(
                "That message is in {mailbox_id}, which is not in the sidebar"
            ));
            return;
        };
        self.pending_select = Some(msg);
        self.focus = Focus::List;
        if idx == self.active_mailbox {
            // Already loaded: place the cursor straight away.
            self.consume_pending_select();
        } else {
            self.sidebar_index = idx;
            self.switch_mailbox(idx);
        }
    }

    /// Queue a background `load_emails` walk for mailbox `idx` of the
    /// active account (P1 step 2). Bumping the generation first makes any
    /// still-in-flight older walk stale, so out-of-order arrivals cannot
    /// clobber a newer result.
    fn request_mailbox_load(&mut self, idx: usize) {
        self.mailbox_load_generation = self.mailbox_load_generation.wrapping_add(1);
        // Any conversation listing is the stream in flight a delta coalesces
        // behind, whichever path asked for it (#0142).
        self.restream.in_flight = self
            .mailbox_lists_conversations(idx)
            .then_some(self.mailbox_load_generation);
        // A patch from now on is logged and replayed over this read (T3).
        self.patches.read_started(self.mailbox_load_generation);
        self.push_action(Action::LoadMailbox {
            mailbox_idx: idx,
            generation: self.mailbox_load_generation,
        });
    }

    /// Drop any in-flight background mailbox load. Called after optimistic
    /// list mutations (archive/delete remove entries before the server
    /// confirms): a walk that started before the mutation could otherwise
    /// resurrect the removed email when it lands.
    fn invalidate_pending_mailbox_loads(&mut self) {
        self.mailbox_load_generation = self.mailbox_load_generation.wrapping_add(1);
    }
}

/// The selection keys a list still holds: each row's own key and, for a
/// conversation header, the members it stands for in the listed mailbox,
/// which a collapsed header carries only in its `member_ids` while its row is
/// keyed by its latest alone (#0142).
fn live_keys(entries: &[EmailEntry]) -> HashSet<EntryKey> {
    entries
        .iter()
        .flat_map(|e| {
            let members = e.header().map_or(&[][..], |h| h.member_ids.as_slice());
            e.key()
                .into_iter()
                .chain(members.iter().copied().map(EntryKey::Msg))
        })
        .collect()
}

/// Drop the rows `gone` names from a list, conversation rows included
/// (#0142).
///
/// A flat row and an expanded member go when their store row does. A header
/// goes once every member it has in the listed mailbox is gone, which is when
/// the conversation leaves the listing, and its expanded members go with it;
/// otherwise it stays with the gone ids struck from its `member_ids`, since a
/// header shares its row id with its newest member and an action on that
/// member alone does not empty the conversation.
fn retain_surviving(entries: &mut Vec<EmailEntry>, gone: &HashSet<MessageRef>) {
    let mut header_gone = false;
    entries.retain_mut(|e| {
        let row_gone = e.msg.is_some_and(|m| gone.contains(&m));
        match &mut e.conv {
            Some(ConvRole::Header(header)) => {
                header_gone = if header.member_ids.is_empty() {
                    row_gone
                } else {
                    header.member_ids.iter().all(|m| gone.contains(m))
                };
                header.member_ids.retain(|m| !gone.contains(m));
                !header_gone
            }
            Some(ConvRole::Member { .. }) => !header_gone && !row_gone,
            None => !row_gone,
        }
    });
}

/// `visible` with every expanded member shown exactly when its header is.
///
/// The narrowings (the `/` filter, flagged-only) judge headers and flat rows;
/// a member is part of its conversation rather than a hit of its own, so it
/// follows the header it is drawn under (#0142).
fn members_follow_headers(emails: &[EmailEntry], visible: &[usize]) -> Vec<usize> {
    let shown: HashSet<usize> = visible.iter().copied().collect();
    let mut out = Vec::with_capacity(visible.len());
    let mut header_shown = false;
    for (i, e) in emails.iter().enumerate() {
        match &e.conv {
            Some(ConvRole::Header(_)) => {
                header_shown = shown.contains(&i);
                if header_shown {
                    out.push(i);
                }
            }
            Some(ConvRole::Member { .. }) => {
                if header_shown {
                    out.push(i);
                }
            }
            None => {
                if shown.contains(&i) {
                    out.push(i);
                }
            }
        }
    }
    out
}
