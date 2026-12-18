//! The website's TUI screenshot (PERSO-187), drawn by the real view code on
//! a made-up sample, Mary Poppins's account on Thursday 3 December 2026 at
//! 09:41, so no real mail is in it; the frame `calendar` alone shows the
//! frozen fixture of [`super::golden_frames`]. Each frame reads that fixed
//! clock, so two runs draw one picture.
//!
//! `scripts/tui-screenshot.sh` runs [`website_screenshot_html`], which writes
//! the frame as an HTML page of coloured cells in the fonts the website and
//! the desktop terminal ship, and captures the page with headless Chromium.

use std::fmt::Write as _;
use std::sync::Arc;

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

use super::golden_frames::{calendar_event, email, mailbox, render_buffer, timed};
use crate::app::{AccountState, App, EmailEntry, MailboxKind, NoteCounts};
use crate::glyphs;
use mp_core::sync_health::SyncHealth;
use mp_protocol::attachment::MessageAttachment;
use mp_protocol::calendar::CalendarInfo;

const WIDTH: u16 = 190;
const HEIGHT: u16 = 50;

const BODY: &str = "Dear Mary,

the Q3 household ledger is attached. Everything is within budget except
the nursery, which ran over again:

  Line                Budget    Actual
  Household            4 200     3 980
  Nursery              1 500     1 870
  Kites and string       120        95

Most of the nursery line is the new medicine cabinet and a rather large
order of sugar. Could we go through it on Thursday at ten, before I leave
for the bank? Jane and Michael would like to be there for the kite item.

The figures are also on the shared ledger page.

Best regards,
George

--
George Banks
Dawes, Tomes, Mousley, Grubbs Fidelity Fiduciary Bank
17 Cherry Tree Lane, London
";

/// Jane's reply in the frames `quoted` and `quoted-open`, by its row and
/// its body: a short answer over the letter it quotes, which the reader
/// folds (PERSO-429).
const KITE_ROW: i64 = 3;
const KITE_REPLY: &str = "Dear Mary,

Michael found some string in the nursery cupboard, so we only need the
tail. Could you bring the blue ribbon on Saturday?

Love,
Jane

On Sat, 28 Nov 2026 at 16:12, Mary Poppins <mary@poppins.example> wrote:
> Dear Jane,
>
> the kite needs a new tail before the fair, and probably some string.
> Ask Michael to look in the nursery cupboard; I believe the old ball
> of string is behind the spinning top.
>
> Practically perfect in every way,
> Mary
";

const MARY: &str = "Mary Poppins <mary@poppins.example>";
const GEORGE: &str = "George Banks <george@banks.example>";

/// George's ledger thread, the mockup's conversation: his first letter,
/// Mary's reply and his latest letter, by their rows, and its subjects.
const LEDGER_FIRST: i64 = 203;
const LEDGER_REPLY: i64 = 202;
const LEDGER_LATEST: i64 = 201;
const LEDGER_TOPIC: &str = "Thursday at ten: Q3 ledger and the nursery";
const LEDGER: &str = "Re: Thursday at ten: Q3 ledger and the nursery";

/// The sample's zone, the mockup's Berlin, on any machine.
fn sample_zone() -> mp_core::calendar_model::Tz {
    "Europe/Berlin".parse().expect("a known zone")
}

/// A letter to Mary in `row`, sent at `at` (`YYYY-MM-DD HH:MM` in Berlin),
/// dated as the daemon lists it: its day in the zone, its instant in UTC.
fn letter(row: i64, from: &str, subject: &str, at: &str, read: bool, attached: bool) -> EmailEntry {
    let local = chrono::NaiveDateTime::parse_from_str(at, "%Y-%m-%d %H:%M")
        .expect("a sample time reads YYYY-MM-DD HH:MM");
    let instant = local
        .and_local_timezone(sample_zone())
        .single()
        .expect("a daytime hour exists once")
        .naive_utc();
    let day = local.format("%Y-%m-%d").to_string();
    let mut e = email(row, from, subject, &day, read, attached, false);
    e.to = MARY.to_string();
    e.date_sort = instant.format("%Y-%m-%dT%H:%M:%S").to_string();
    e
}

/// The list index of the letter in `row`.
fn row_index(app: &App, row: i64) -> usize {
    app.emails
        .iter()
        .position(|e| e.msg.map(crate::app::MessageRef::row_id) == Some(row))
        .expect("the sample holds the row")
}

/// The frame: an account with a few mailboxes, a busy inbox, the cursor on
/// George's ledger letter, whose body shows on the right.
fn demo_app() -> App {
    let mut app = App::default_for_tests();
    app.account_config.name = "poppins".to_string();
    app.account_config.default_from = MARY.to_string();
    // The sample's clock reads Berlin time, the mockup's, on any machine.
    app.calendar_view.zone = sample_zone();
    // One account, open, whose last sync went through, for the sync pill;
    // [`stamp_clock`] moves it a minute before the frame's clock.
    let mut account = AccountState::new(app.account_config.clone());
    account.opening = false;
    account.sync_health = SyncHealth::Ok {
        at: crate::app::calendar_now().with_timezone(&chrono::Local),
    };
    app.accounts = vec![account];
    app.mailboxes = vec![
        mailbox("Inbox", glyphs::MAILBOX_INBOX.get(), MailboxKind::Inbox),
        mailbox("Drafts", glyphs::DRAFTS.get(), MailboxKind::Drafts),
        mailbox("Sent", glyphs::MAILBOX_SENT.get(), MailboxKind::Sent),
        mailbox(
            "Archive",
            glyphs::MAILBOX_ARCHIVE.get(),
            MailboxKind::Archive,
        ),
    ];
    // The Inbox on the sample's Thursday before 09:41, newest first, so the
    // list reads today, yesterday, this week, last week and older; George's
    // two letters are those of the conversation frame's thread.
    let rows: [(i64, &str, &str, &str, bool, bool); 13] = [
        (
            LEDGER_LATEST,
            GEORGE,
            LEDGER,
            "2026-12-03 09:12",
            false,
            false,
        ),
        (
            1,
            "Bert <bert@cherrytree.example>",
            "Chalk pictures for Saturday's fair",
            "2026-12-03 08:47",
            false,
            false,
        ),
        (
            2,
            "Admiral Boom <boom@cherrytree.example>",
            "The cannon fires at eight sharp, as always",
            "2026-12-03 08:00",
            true,
            false,
        ),
        (
            KITE_ROW,
            "Jane Banks <jane@banks.example>",
            "Re: The kite needs a new tail",
            "2026-12-02 18:20",
            false,
            false,
        ),
        (
            4,
            "Uncle Albert <albert@laughing.example>",
            "Tea on the ceiling, Sunday?",
            "2026-12-02 11:05",
            true,
            false,
        ),
        (
            5,
            "Ellen <ellen@cherrytree.example>",
            "Re: Sugar order for the nursery",
            "2026-12-01 15:40",
            true,
            true,
        ),
        (
            LEDGER_FIRST,
            GEORGE,
            LEDGER_TOPIC,
            "2026-11-30 17:30",
            true,
            true,
        ),
        (
            6,
            "Bank of England <noreply@boe.example>",
            "Your statement for November",
            "2026-11-30 07:00",
            true,
            true,
        ),
        (
            7,
            "Mrs Brill <brill@cherrytree.example>",
            "Kitchen inventory and the missing spoons",
            "2026-11-27 10:15",
            true,
            false,
        ),
        (
            8,
            "Winifred Banks <winifred@votes.example>",
            "Votes for Women: meeting minutes",
            "2026-11-25 19:30",
            true,
            true,
        ),
        (
            9,
            "Michael Banks <michael@banks.example>",
            "Tuppence a bag",
            "2026-11-22 16:00",
            true,
            false,
        ),
        (
            10,
            "Constable Jones <jones@police.example>",
            "Lost umbrella handed in at the station",
            "2026-11-20 14:00",
            true,
            false,
        ),
        (
            11,
            "Penguin Waiters <hello@penguins.example>",
            "Reservation confirmed: tea for four",
            "2026-11-18 12:30",
            true,
            false,
        ),
    ];
    let emails: Vec<_> = rows
        .iter()
        .map(|&(row, from, subject, at, read, attached)| {
            letter(row, from, subject, at, read, attached)
        })
        .collect();
    app.mailbox_counts = vec![emails.len(), 2, 366, 1284];
    app.emails = Arc::new(emails);
    app.email_cache = vec![Some(Arc::clone(&app.emails)), None, None, None];
    // The Inbox's unread letters, as `mailbox.list` counts them.
    app.mailbox_unread = vec![app.emails.iter().filter(|e| !e.read).count(), 0, 0, 0];
    app.rebuild_visible();
    app.list_index = row_index(&app, LEDGER_FIRST);
    app.prime_preview_body(BODY);
    // The open letter is George's first of the three letters the
    // conversation frame counts, oldest first; Mary's reply between them
    // sits in Sent.
    app.prime_thread_position(LEDGER_FIRST, &[LEDGER_FIRST, LEDGER_REPLY, LEDGER_LATEST]);
    app.prime_preview_attachments(vec![
        attachment(1, "Q3-household-ledger.pdf", 253_952),
        attachment(2, "cabinet-receipt.jpg", 1_258_291),
    ]);
    // The agent notes the sidebar counts, as the cards mockup shows them.
    app.note_tally.insert(
        "poppins".to_string(),
        NoteCounts {
            open: 2,
            handed_off: 1,
            done: 2,
        },
    );
    // Today's timed events the sidebar closes on, as the mockup's fixture
    // has them, on whatever day the frame is drawn.
    let zone = app.calendar_view.zone;
    let day = crate::app::calendar_now().with_timezone(&zone).date_naive();
    let at = |hour, minute| {
        day.and_hms_opt(hour, minute, 0)
            .and_then(|time| time.and_local_timezone(zone).single())
            .expect("a daytime hour exists once")
            .to_rfc3339()
    };
    let events = [
        (
            "household",
            "ledger",
            "Q3 ledger with George",
            (10, 0),
            (11, 0),
        ),
        ("household", "sweep", "Chimney sweep", (10, 30), (12, 0)),
        (
            "nursery",
            "chalk",
            "Chalk pictures with Bert",
            (14, 0),
            (15, 0),
        ),
    ]
    .map(|(calendar, id, title, start, end)| {
        calendar_event(
            "poppins",
            calendar,
            id,
            title,
            timed(&at(start.0, start.1), &at(end.0, end.1)),
        )
    });
    app.land_today(
        "poppins",
        day,
        events.to_vec(),
        vec![
            calendar_info("household", "Banks household", "#D7A2E8"),
            calendar_info("nursery", "Nursery", "#6DB6DA"),
        ],
    );
    app.set_status("Synced poppins: 2 new".to_string());
    app
}

/// A calendar of the account `poppins` in its colour.
fn calendar_info(id: &str, name: &str, color: &str) -> CalendarInfo {
    CalendarInfo {
        account: "poppins".to_string(),
        id: id.to_string(),
        name: name.to_string(),
        color: Some(color.to_string()),
        is_default: id == "household",
        can_edit: true,
        visible: true,
        backend: "graph".to_string(),
        features: Vec::new(),
    }
}

/// Thursday 3 December 2026 at 09:41 in Berlin, the clock of every frame
/// on the sample, as the mockup has it.
const THURSDAY: &str = "2026-12-03T08:41:00Z";

/// The frames' clock held at [`THURSDAY`] on this thread until dropped.
fn pin_thursday() -> crate::app::test_clock::PinnedNow {
    crate::app::test_clock::PinnedNow::set(THURSDAY.parse().expect("a fixed instant"))
}

/// The frame's sync and Activity times a minute before its clock, the
/// mockup's `synced 09:40` at 09:41, so a picture does not read the
/// machine's clock (PERSO-429).
fn stamp_clock(app: &mut App) {
    let synced = crate::app::calendar_now() - chrono::Duration::minutes(1);
    for account in &mut app.accounts {
        if let SyncHealth::Ok { at } = &mut account.sync_health {
            *at = synced.with_timezone(&chrono::Local);
        }
    }
    // The Activity card writes the machine's zone; its entries carry the
    // sample zone's wall time in it, so they read alike on any machine.
    let wall = synced
        .with_timezone(&app.calendar_view.zone)
        .naive_local()
        .and_local_timezone(chrono::Local)
        .earliest()
        .expect("a wall time a minute off the hour exists");
    for entry in &mut app.status_log {
        entry.timestamp = wall;
    }
}

/// `hour:minute` on `day` of the sample's week in Berlin, as the daemon
/// sends an instant.
fn sample_instant(app: &App, day: u32, hour: u32, minute: u32) -> String {
    chrono::NaiveDate::from_ymd_opt(2026, 12, day)
        .and_then(|date| date.and_hms_opt(hour, minute, 0))
        .and_then(|time| time.and_local_timezone(app.calendar_view.zone).single())
        .expect("a daytime hour of the sample's week exists once")
        .with_timezone(&chrono::Utc)
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

/// The week grid of the sample, Monday 30 November to Sunday 6 December,
/// today the Thursday, with the mockup's events (`kit/fixture.py`, a week
/// earlier) over Mary's two calendars, the cursor on the ledger meeting.
fn poppins_calendar_week() -> App {
    use mp_protocol::calendar::CalendarPerson;
    let mut app = demo_app();
    app.view = crate::app::View::Calendar;
    let person = |name: &str, email: &str| CalendarPerson {
        name: Some(name.into()),
        email: email.into(),
    };
    let event = |app: &App,
                 calendar: &str,
                 id: &str,
                 title: &str,
                 day: u32,
                 start: (u32, u32),
                 end: (u32, u32),
                 location: &str| {
        let mut event = calendar_event(
            "poppins",
            calendar,
            id,
            title,
            timed(
                &sample_instant(app, day, start.0, start.1),
                &sample_instant(app, day, end.0, end.1),
            ),
        );
        event.location = (!location.is_empty()).then(|| location.to_string());
        event
    };
    let mut holiday = calendar_event(
        "poppins",
        "nursery",
        "holiday",
        "Bank holiday for the nursery",
        crate::app::CalendarEventTime::AllDay {
            start: "2026-11-30".into(),
            end: "2026-12-01".into(),
        },
    );
    holiday.show_as = "free".into();
    let march = event(
        &app,
        "household",
        "march",
        "Votes for Women march",
        30,
        (14, 0),
        (16, 0),
        "The square",
    );
    let kite = event(
        &app,
        "nursery",
        "kite",
        "Kite repairs",
        1,
        (10, 0),
        (11, 0),
        "Nursery",
    );
    let mut sugar = event(
        &app,
        "household",
        "sugar",
        "Sugar delivery",
        1,
        (15, 0),
        (15, 30),
        "",
    );
    sugar.cancelled = true;
    let birds = event(
        &app,
        "nursery",
        "birds",
        "Feed the birds",
        2,
        (8, 30),
        (9, 15),
        "St Paul's steps",
    );
    let mut tea = event(
        &app,
        "nursery",
        "tea",
        "Tea with Uncle Albert",
        2,
        (16, 0),
        (17, 30),
        "On the ceiling",
    );
    tea.organizer = Some(person("Uncle Albert", "albert@laughing.example"));
    tea.own_response = "tentative".into();
    tea.show_as = "tentative".into();
    let mut ledger = event(
        &app,
        "household",
        "ledger",
        "Q3 ledger with George",
        3,
        (10, 0),
        (11, 0),
        "The study",
    );
    ledger.organizer = Some(person("George Banks", "george@banks.example"));
    ledger.own_response = "accepted".into();
    let sweep = event(
        &app,
        "household",
        "sweep",
        "Chimney sweep",
        3,
        (10, 30),
        (12, 0),
        "Rooftops",
    );
    let chalk = event(
        &app,
        "nursery",
        "chalk",
        "Chalk pictures with Bert",
        3,
        (14, 0),
        (15, 0),
        "Park gate",
    );
    let mut lost = event(
        &app,
        "nursery",
        "lost",
        "Lost property hand-over",
        4,
        (11, 0),
        (11, 30),
        "Police station, Cherry Tree Lane",
    );
    lost.organizer = Some(person("Constable Jones", "jones@police.example"));
    lost.own_response = "needs-action".into();
    let mut board = event(
        &app,
        "household",
        "board",
        "Bank board meeting",
        4,
        (15, 0),
        (17, 0),
        "",
    );
    board.organizer = Some(person("Mr Dawes Senior", "dawes@fidelity-bank.example"));
    board.own_response = "declined".into();
    let fair = event(
        &app,
        "nursery",
        "fair",
        "Saturday fair",
        5,
        (10, 0),
        (13, 0),
        "The park",
    );
    let dance = event(
        &app,
        "nursery",
        "dance",
        "Rooftop dance",
        5,
        (20, 0),
        (23, 0),
        "Rooftops",
    );
    let flying = event(
        &app,
        "nursery",
        "flying",
        "Kite flying",
        6,
        (11, 0),
        (12, 30),
        "North lawn",
    );
    let thursday = chrono::NaiveDate::from_ymd_opt(2026, 12, 3).expect("a date");
    let cv = &mut app.calendar_view;
    cv.loaded = true;
    cv.today = thursday;
    cv.anchor = chrono::NaiveDate::from_ymd_opt(2026, 11, 30).expect("a date");
    cv.layout = crate::app::CalendarLayout::Week;
    cv.error = None;
    // `calendar.view`'s order: by start, an all-day event first on its day.
    cv.events = vec![
        holiday, march, kite, sugar, birds, tea, ledger, sweep, chalk, lost, board, fair, dance,
        flying,
    ];
    cv.calendars = vec![
        calendar_info("household", "Banks household", "#D7A2E8"),
        calendar_info("nursery", "Nursery", "#6DB6DA"),
    ];
    cv.list_index = 0;
    app.recompute_calendar_entries(Some(("poppins".into(), "ledger".into(), thursday)));
    app
}

/// The mail view on the sample's Thursday, George's ledger letter grouped
/// with the mockup's conversation (`kit/fixture.py`, a week earlier): his
/// two letters, Mary's reply and her two drafts, the cursor on her reply.
fn poppins_conversation() -> App {
    use crate::app::{ConvHeader, ConvRole, MessageRef};
    let mut app = demo_app();
    app.list_modes.grouped_by_default = true;
    let thread = "<ledger@banks.example>";
    // A member of the thread: `day` and `time` in Berlin in the sample's
    // week, in `mailbox`, from `from` to `to`.
    let member = |row: i64, from: &str, to: &str, day: &str, time: &str, mailbox: &str| {
        let subject = if row == LEDGER_FIRST {
            LEDGER_TOPIC
        } else {
            LEDGER
        };
        let mut e = letter(row, from, subject, &format!("{day} {time}"), true, false);
        e.to = to.to_string();
        e.status = crate::app::status_for_mailbox(mailbox);
        e.conv = Some(ConvRole::Member {
            thread_id: thread.to_string(),
            mailbox: mailbox.to_string(),
            own: from == MARY,
        });
        e
    };
    let draft = |id: &str, to: &str, time: &str, sync| {
        let mut e = member(
            0,
            MARY,
            to,
            "2026-12-03",
            time,
            mp_core::selector::DRAFTS_MAILBOX,
        );
        e.msg = None;
        e.draft_id = Some(id.to_string());
        e.draft_sync = Some(sync);
        e
    };
    let mut latest = member(LEDGER_LATEST, GEORGE, MARY, "2026-12-03", "09:12", "inbox");
    latest.read = false;
    let mut first = member(LEDGER_FIRST, GEORGE, MARY, "2026-11-30", "17:30", "inbox");
    first.has_attachments = true;
    let members = vec![
        draft(
            "ledger-winifred",
            "Winifred Banks <winifred@votes.example>",
            "09:38",
            mp_protocol::state::DraftSyncState::Pending,
        ),
        draft(
            "ledger-george",
            GEORGE,
            "09:30",
            mp_protocol::state::DraftSyncState::Synced,
        ),
        latest,
        member(LEDGER_REPLY, MARY, GEORGE, "2026-12-01", "08:05", "sent"),
        first,
    ];
    let mut header = letter(
        LEDGER_LATEST,
        GEORGE,
        LEDGER,
        "2026-12-03 09:12",
        false,
        true,
    );
    header.conv = Some(ConvRole::Header(ConvHeader {
        thread_id: thread.to_string(),
        count: members.len() as u64,
        participants: vec!["George Banks".into(), "Mary Poppins".into()],
        member_ids: [LEDGER_LATEST, LEDGER_REPLY, LEDGER_FIRST]
            .map(MessageRef::new)
            .to_vec(),
        latest_read: false,
        date_display: header.date_display.clone(),
        date_sort: header.date_sort.clone(),
        expanded: true,
        ..Default::default()
    }));
    let mut emails = vec![header];
    emails.extend(members);
    // The rest of the Inbox, George's two letters now in their thread.
    let threaded = [LEDGER_LATEST, LEDGER_FIRST].map(MessageRef::new);
    emails.extend(
        app.emails
            .iter()
            .filter(|e| !e.msg.is_some_and(|m| threaded.contains(&m)))
            .cloned(),
    );
    app.emails = Arc::new(emails);
    app.email_cache = vec![Some(Arc::clone(&app.emails)), None, None, None];
    app.rebuild_visible();
    // The header, the two drafts, George's latest letter, then Mary's reply.
    app.list_index = 4;
    app.prime_preview_body(MARYS_REPLY);
    // No sync pill here: at 160 columns it would take the width of
    // `Esc Back`, the way out of the conversation this picture shows.
    for account in &mut app.accounts {
        account.sync_health = SyncHealth::Unknown;
    }
    app
}

/// Mary's reply in the conversation frame, the mockup's snippet of it.
const MARYS_REPLY: &str = "Dear George,

the cabinet was a necessity, and so was the sugar. Thursday at ten?

Practically perfect in every way,
Mary
";

/// The contacts view of the sample: the people of its mail, ranked by how
/// much Mary writes with them, the cursor on George.
fn poppins_contacts() -> App {
    use mp_core::contacts::{Contact, ContactIndex, ContactSource};
    let mut app = demo_app();
    app.view = crate::app::View::Contacts;
    let contact = |address: &str, name: &str, sent_to: u32, sent_cc: u32, received: u32| Contact {
        address: address.to_string(),
        display_name: name.to_string(),
        sent_to,
        sent_cc,
        received,
        first_seen: "2026-01-04T08:00:00+00:00".into(),
        last_seen: "2026-12-03T08:12:00+00:00".into(),
        source: ContactSource::Local,
    };
    let contacts = [
        contact("george@banks.example", "George Banks", 18, 2, 31),
        contact("jane@banks.example", "Jane Banks", 9, 1, 12),
        contact("winifred@votes.example", "Winifred Banks", 6, 4, 8),
        contact("bert@cherrytree.example", "Bert", 5, 0, 7),
        contact("ellen@cherrytree.example", "Ellen", 3, 2, 4),
        contact("albert@laughing.example", "Uncle Albert", 2, 0, 3),
        contact("boom@cherrytree.example", "Admiral Boom", 1, 0, 6),
        contact("jones@police.example", "Constable Jones", 0, 0, 2),
    ]
    .into_iter()
    .map(|c| (c.address.clone(), c))
    .collect();
    app.contacts_view.index = Some(ContactIndex {
        account: "poppins".into(),
        contacts,
        built_at: "2026-12-03T08:12:00+00:00".into(),
        extractor_version: mp_core::contacts::EXTRACTOR_VERSION,
    });
    app.contacts_view.loaded = true;
    app.recompute_contact_matches();
    app.contacts_view.list_index = 0;
    app
}

/// A listed attachment, not an inline image.
fn attachment(part: u32, name: &str, size: u64) -> MessageAttachment {
    MessageAttachment {
        part,
        name: name.to_string(),
        size,
        inline: false,
    }
}

/// A colour as CSS, `None` for the terminal's own.
fn css(color: Color) -> Option<String> {
    let named = |hex: &str| Some(hex.to_string());
    match color {
        Color::Reset => None,
        Color::Rgb(r, g, b) => Some(format!("#{r:02x}{g:02x}{b:02x}")),
        Color::Black => named("#1e1e2e"),
        Color::Red => named("#f38ba8"),
        Color::Green => named("#a6e3a1"),
        Color::Yellow => named("#f9e2af"),
        Color::Blue => named("#89b4fa"),
        Color::Magenta => named("#cba6f7"),
        Color::Cyan => named("#94e2d5"),
        Color::Gray => named("#bac2de"),
        Color::DarkGray => named("#6c7086"),
        Color::LightRed => named("#f38ba8"),
        Color::LightGreen => named("#a6e3a1"),
        Color::LightYellow => named("#f9e2af"),
        Color::LightBlue => named("#89b4fa"),
        Color::LightMagenta => named("#f5c2e7"),
        Color::LightCyan => named("#94e2d5"),
        Color::White => named("#cdd6f4"),
        // The cube and the ramp have one value in every terminal; the
        // sixteen system colours are the terminal's own.
        Color::Indexed(i) => Some(match crate::theme::xterm_rgb(i) {
            Some((r, g, b)) => format!("#{r:02x}{g:02x}{b:02x}"),
            None => format!("var(--c{i}, #cdd6f4)"),
        }),
    }
}

/// The page's own ground and text, the terminal's colours a `Reset` cell
/// takes, which a reversed cell swaps.
const TERM_BG: &str = "#1e1e2e";
const TERM_FG: &str = "#cdd6f4";

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// `buffer` as one HTML page, each run of equally styled cells a span.
fn html(buffer: &Buffer, fonts: &str) -> String {
    let area = buffer.area;
    let mut rows = String::new();
    for y in 0..area.height {
        let mut line = String::new();
        let mut run = String::new();
        let mut style = String::new();
        let mut skip = 0;
        for x in 0..area.width {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let cell = &buffer[(x, y)];
            let symbol = cell.symbol();
            skip = unicode_width::UnicodeWidthStr::width(symbol).saturating_sub(1);
            // A reversed cell swaps its colours, the terminal's own standing
            // in for a `Reset` one, as a terminal does.
            let (fg, bg) = if cell.modifier.contains(Modifier::REVERSED) {
                (
                    css(cell.bg).or_else(|| Some(TERM_BG.to_string())),
                    css(cell.fg).or_else(|| Some(TERM_FG.to_string())),
                )
            } else {
                (css(cell.fg), css(cell.bg))
            };
            let mut css_style = String::new();
            if let Some(fg) = fg {
                let _ = write!(css_style, "color:{fg};");
            }
            if let Some(bg) = bg {
                let _ = write!(css_style, "background:{bg};");
            }
            if cell.modifier.contains(Modifier::BOLD) {
                css_style.push_str("font-weight:700;");
            }
            if cell.modifier.contains(Modifier::ITALIC) {
                css_style.push_str("font-style:italic;");
            }
            if cell.modifier.contains(Modifier::DIM) {
                css_style.push_str("opacity:.6;");
            }
            if cell.modifier.contains(Modifier::UNDERLINED) {
                css_style.push_str("text-decoration:underline;");
            }
            // Every cell is its own fixed-width box, so a glyph a fallback
            // font draws wider or narrower never moves the cells after it.
            let glyph = if skip > 0 {
                format!("<i style=\"width:{}ch\">{}</i>", skip + 1, escape(symbol))
            } else {
                format!("<i>{}</i>", escape(symbol))
            };
            if css_style != style {
                if !run.is_empty() {
                    let _ = write!(line, "<span style=\"{style}\">{run}</span>");
                    run.clear();
                }
                style = css_style;
            }
            run.push_str(&glyph);
        }
        if !run.is_empty() {
            let _ = write!(line, "<span style=\"{style}\">{run}</span>");
        }
        let _ = write!(rows, "<div>{line}</div>");
    }
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><style>
@font-face{{font-family:'JetBrains Mono';font-weight:100 800;src:url('{fonts}/JetBrainsMono-Variable.woff2')}}
@font-face{{font-family:'Symbols Nerd Font Mono';src:url('{fonts}/SymbolsNerdFontMono-Regular.woff2')}}
html,body{{margin:0;background:#000}}
#term{{display:inline-block;padding:10px;background:#1e1e2e;color:#cdd6f4;
font:13px/16px 'JetBrains Mono','Symbols Nerd Font Mono',monospace;white-space:pre;
font-variant-ligatures:none}}
#term div{{height:16px}}
#term span{{display:inline-block;height:16px;vertical-align:top}}
#term i{{display:inline-block;width:1ch;font-style:normal;overflow:visible;vertical-align:top;position:relative;z-index:1}}
</style></head><body><div id=\"term\">{rows}</div></body></html>"
    )
}

/// The frame `$MP_TUI_SCREENSHOT_FRAME` names, the website's when unset: a
/// picture of another view or state, to show a change of the TUI's look.
fn frame_app() -> App {
    frame_named(&std::env::var("MP_TUI_SCREENSHOT_FRAME").unwrap_or_default())
}

/// The screenshot frame called `frame`, as `$MP_TUI_SCREENSHOT_FRAME` names it.
fn frame_named(frame: &str) -> App {
    let mut app = sample_frame(frame);
    stamp_clock(&mut app);
    app
}

/// The app of the screenshot frame called `frame`, before [`stamp_clock`].
fn sample_frame(frame: &str) -> App {
    match frame {
        "" | "mail" => demo_app(),
        "contacts" => poppins_contacts(),
        "calendar" => super::golden_frames::calendar_fixture(),
        // The week grid on the sample's Thursday at 09:41, so the now line
        // shows.
        "calendar-week" => poppins_calendar_week(),
        // The mail view in an open conversation on the same Thursday, the
        // cursor on Mary's reply in its middle, so the reader shows members
        // above and below the open one.
        "conversation" => poppins_conversation(),
        // The command palette over the mail view, `s` typed so the query,
        // its matches and the groups left show.
        "palette" => {
            let mut app = demo_app();
            app.overlay = super::super::app::Overlay::Palette(
                super::super::app::CommandPalette::new(app.theme_name),
            );
            app.handle_key(crossterm::event::KeyCode::Char('s').into());
            app
        }
        // The mail view on Jane's reply, the body focused, its quoted
        // letter folded or, after `T`, shown (PERSO-429).
        "quoted" | "quoted-open" => {
            let mut app = demo_app();
            app.list_index = row_index(&app, KITE_ROW);
            app.prime_preview_body(KITE_REPLY);
            app.focus = super::super::app::Focus::Preview;
            if frame == "quoted-open" {
                app.handle_key(crossterm::event::KeyCode::Char('T').into());
            }
            app
        }
        // The help overlay over the mail view.
        "help" => {
            let mut app = demo_app();
            app.overlay = super::super::app::Overlay::Help;
            app
        }
        // The mail view with the `g` leader pending.
        "leader" => {
            let mut app = demo_app();
            app.handle_key(crossterm::event::KeyCode::Char('g').into());
            app
        }
        // The mail view after two health checks warned, their lines in the
        // activity log only, so the narrow status line raises its warning
        // pill (PERSO-429).
        "alert" => {
            let mut app = demo_app();
            for (name, detail) in [
                ("calendar:work", "token expires in 2 days"),
                ("account:poppins", "last sync 3 hours ago"),
            ] {
                let check = mp_protocol::diagnostic::HealthCheck {
                    name: name.to_string(),
                    status: mp_protocol::diagnostic::CheckStatus::Warn,
                    detail: detail.to_string(),
                };
                crate::events::land_check(&mut app, &check);
            }
            app
        }
        // The week grid after an event failed to save behind another
        // overlay: the Calendar view says no status message, so its narrow
        // status line raises the error pill (PERSO-429).
        "calendar-alert" => {
            let mut app = poppins_calendar_week();
            app.set_status_level(
                "Could not create the event: calendar unreachable; n reopens the event form"
                    .to_string(),
                crate::app::StatusLevel::Error,
            );
            app
        }
        // The contacts view with the `g` leader pending.
        "contacts-leader" => {
            let mut app = poppins_contacts();
            app.handle_key(crossterm::event::KeyCode::Char('g').into());
            app
        }
        other => panic!("MP_TUI_SCREENSHOT_FRAME: no frame {other:?}"),
    }
}

/// The website's frame shows its sidebar counts, not the loading marker of
/// an account whose store is still opening: the inbox's unread letters and
/// the drafts' own count at the end of their rows, none beside the rest.
#[test]
fn the_website_frame_shows_the_mailbox_counts() {
    let mut app = demo_app();
    let unread = app.mailbox_unread[0].to_string();
    let buffer = render_buffer(&mut app, WIDTH, HEIGHT);
    let text = super::golden_frames::text_rows(&buffer);
    assert!(!text.contains("··"), "{text}");
    for (label, count) in [
        ("Inbox", &unread[..]),
        ("Drafts", "2"),
        ("Sent", ""),
        ("Archive", ""),
    ] {
        // What the row holds between the name and the card's right edge;
        // a top border is left out, where the list card names its mailbox.
        let shown = text
            .lines()
            .filter(|line| !line.contains('\u{256D}'))
            .find_map(|line| line.split_once(&format!(" {label} ")))
            .and_then(|(_, rest)| rest.split('\u{2502}').next())
            .map(str::trim);
        assert_eq!(shown, Some(count), "{label}: {text}");
    }
}

/// The status line of the screenshot frame `frame` at `width` columns, on the
/// screenshot's clock.
fn status_line_of(frame: &str, width: u16) -> String {
    let _now = pin_thursday();
    let mut app = frame_named(frame);
    let buffer = render_buffer(&mut app, width, 44);
    super::golden_frames::row_text(&buffer, 43)
}

/// The contacts frame at 100 columns, its sync pill beside the mode, still
/// hints `Enter / n Compose`, the view's main action: `r Refresh` and `v
/// vCard` give way before it (PERSO-429).
#[test]
fn the_contacts_frame_at_100_columns_hints_compose() {
    let row = status_line_of("contacts", 100);
    assert!(row.contains("synced 09:40"), "{row}");
    assert!(row.contains("  Enter / n Compose  "), "{row}");
}

/// The open conversation at 160 columns keeps its place pill and still
/// hints `Esc Back`, the way back to the list (PERSO-429).
#[test]
fn the_conversation_frame_hints_esc_back_beside_its_place() {
    let row = status_line_of("conversation", 160);
    assert!(row.contains("[ 2/3 ]"), "{row}");
    assert!(row.contains("Esc Back"), "{row}");
}

/// The reader on a quoting reply hints the quote fold beside `Esc Back` and
/// `Space Views` at 160 columns: `T Quotes` outranks `e Editor`, which gives
/// way in its place and joins them from 165 (PERSO-429).
#[test]
fn the_quoted_frame_hints_the_quote_fold() {
    let row = status_line_of("quoted", 160);
    for hint in ["T Quotes", "Esc Back", "Space Views"] {
        assert!(row.contains(hint), "{hint}: {row}");
    }
    assert!(!row.contains("e Editor"), "{row}");
    let row = status_line_of("quoted", 165);
    for hint in ["e Editor", "T Quotes", "Esc Back", "Space Views"] {
        assert!(row.contains(hint), "{hint}: {row}");
    }
}

/// Every row of the screenshot frame `frame` at 160 by 44, on the clock
/// `scripts/tui-screenshot.sh` sets.
fn frame_text(frame: &str) -> String {
    let _now = pin_thursday();
    let mut app = frame_named(frame);
    let buffer = render_buffer(&mut app, 160, 44);
    super::golden_frames::text_rows(&buffer)
}

/// The line of `text` holding `needle`, or the whole text to show a miss.
fn line_with<'a>(text: &'a str, needle: &str) -> &'a str {
    text.lines()
        .find(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("no line with {needle:?}:\n{text}"))
}

/// The week grid, the open conversation and the contacts are pictures of
/// the mail frame's world: Mary's account in the top right, English titles,
/// none of the golden fixture's (PERSO-429).
#[test]
fn the_screenshot_frames_share_the_poppins_sample() {
    for frame in ["mail", "calendar-week", "conversation", "contacts"] {
        let text = frame_text(frame);
        let top = text.lines().next().unwrap_or_default();
        assert!(top.contains("poppins"), "{frame}: {top}");
        assert!(top.contains("mary@poppins.example"), "{frame}: {top}");
        for german in ["fixture", "Statusbericht", "Planung", "Anna Weber"] {
            assert!(!text.contains(german), "{frame}: {german}\n{text}");
        }
    }
}

/// The week grid is the sample's week, Monday 30 November to Sunday 6
/// December, on its Thursday at 09:41, the mockup's events in it, and it
/// carries the sync pill the mail frame does (PERSO-429).
#[test]
fn the_calendar_frame_shows_the_sample_week_and_its_sync() {
    let text = frame_text("calendar-week");
    for event in [
        "Kite repairs",
        "Feed the bir",
        "Q3 ledger",
        "Chimney sweep",
        "Saturday fair",
        "Kite flying",
    ] {
        assert!(text.contains(event), "{event}\n{text}");
    }
    assert!(text.contains("Thu 3"), "{text}");
    assert!(text.contains("09:41"), "{text}");
    let status = text.lines().last().unwrap_or_default();
    assert!(status.contains("synced 09:40"), "{status}");
}

/// The open conversation is George's ledger thread, the cursor on Mary's
/// own reply, whose header reads `sent` and is addressed to George
/// (PERSO-429).
#[test]
fn the_conversation_frame_opens_marys_sent_reply() {
    let text = frame_text("conversation");
    assert!(text.contains("Thursday at ten"), "{text}");
    let header = line_with(&text, "mary@poppins.example  ");
    assert!(header.contains("sent"), "{header}");
    assert!(!header.contains("inbox"), "{header}");
    let to = line_with(&text, "to ");
    assert!(to.contains("George Banks"), "{to}");
}

/// The contacts are the people of the sample's mail.
#[test]
fn the_contacts_frame_lists_the_sample_correspondents() {
    let text = frame_text("contacts");
    for name in ["George Banks", "Bert", "Admiral Boom"] {
        assert!(text.contains(name), "{name}\n{text}");
    }
}

/// Two renders of the mail frame on the screenshot's clock are one
/// picture: its sync pill and its Activity entry read the frame's clock,
/// not the machine's (PERSO-429).
#[test]
fn the_mail_frame_draws_one_picture_on_its_clock() {
    let first = frame_text("mail");
    let status = first.lines().last().unwrap_or_default();
    assert!(status.contains("synced 09:40"), "{status}");
    line_with(&first, "09:40 Synced");
    assert_eq!(first, frame_text("mail"));
}

/// Every frame on the sample reads its Thursday at 09:41: each sync pill
/// says `synced 09:40`, and the conversation's members show their own
/// Berlin times, George's latest letter at 09:12 and the pending draft at
/// 09:38, not an hour later (PERSO-429).
#[test]
fn the_poppins_frames_share_one_thursday_clock() {
    for frame in [
        "mail",
        "contacts",
        "quoted",
        "calendar-week",
        "conversation",
    ] {
        let text = frame_text(frame);
        assert!(!text.contains("16:59"), "{frame}\n{text}");
        // A sync time, not a draft's `synced` state.
        for (at, _) in text.match_indices("synced ") {
            let time = &text[at + "synced ".len()..];
            if time.starts_with(|c: char| c.is_ascii_digit()) {
                assert!(time.starts_with("09:40"), "{frame}\n{text}");
            }
        }
    }
    for frame in ["mail", "contacts", "quoted"] {
        let text = frame_text(frame);
        let status = text.lines().last().unwrap_or_default();
        assert!(status.contains("synced 09:40"), "{frame}: {status}");
    }
    let mail = frame_text("mail");
    assert!(mail.contains("09:12"), "{mail}");
    let conversation = frame_text("conversation");
    for time in ["09:12", "09:38"] {
        assert!(conversation.contains(time), "{time}\n{conversation}");
    }
    for time in ["10:12", "10:38"] {
        assert!(!conversation.contains(time), "{time}\n{conversation}");
    }
}

/// Every letter of the sample is Mary's: the open one in the mail and the
/// quoted frames is addressed to her, never to the golden fixture's owner
/// (PERSO-429).
#[test]
fn the_sample_letters_are_addressed_to_mary() {
    for frame in ["mail", "quoted"] {
        let text = frame_text(frame);
        line_with(&text, "to Mary Poppins");
        assert!(!text.contains("sylvain@"), "{frame}\n{text}");
    }
}

/// The open letter of the mail frame is George's first ledger letter, the
/// first of the three the conversation frame counts (PERSO-429).
#[test]
fn the_mail_frame_counts_the_conversation_frames_thread() {
    let text = frame_text("mail");
    assert!(text.contains("1 of 3 in conversation"), "{text}");
    assert!(!text.contains("of 5"), "{text}");
}

/// Write the page to `$MP_TUI_SCREENSHOT_HTML`, with the fonts read from
/// `$MP_TUI_SCREENSHOT_FONTS`. Ignored: `scripts/tui-screenshot.sh` runs it.
/// `$MP_TUI_SCREENSHOT_COLS` and `$MP_TUI_SCREENSHOT_ROWS` set another
/// width and height than the website's.
#[test]
#[ignore = "run by scripts/tui-screenshot.sh"]
fn website_screenshot_html() {
    let out = std::env::var("MP_TUI_SCREENSHOT_HTML").expect("MP_TUI_SCREENSHOT_HTML");
    let fonts = std::env::var("MP_TUI_SCREENSHOT_FONTS").expect("MP_TUI_SCREENSHOT_FONTS");
    let width = std::env::var("MP_TUI_SCREENSHOT_COLS").map_or(WIDTH, |cols| {
        cols.parse()
            .expect("MP_TUI_SCREENSHOT_COLS is a column count")
    });
    let height = std::env::var("MP_TUI_SCREENSHOT_ROWS").map_or(HEIGHT, |rows| {
        rows.parse().expect("MP_TUI_SCREENSHOT_ROWS is a row count")
    });
    // The sample's Thursday morning, so its list reads times, `yesterday`
    // and weekdays (PERSO-429).
    let _now = pin_thursday();
    // `$MP_TUI_SCREENSHOT_DEPTH` draws at a reduced colour depth: `256` or
    // `none`, true colour when unset (PERSO-429).
    let depth = match std::env::var("MP_TUI_SCREENSHOT_DEPTH")
        .unwrap_or_default()
        .as_str()
    {
        "" | "truecolor" => crate::theme::Depth::TrueColor,
        "256" => crate::theme::Depth::Ansi256,
        "none" => crate::theme::Depth::NoColor,
        other => panic!("MP_TUI_SCREENSHOT_DEPTH: no depth {other:?}"),
    };
    // `$MP_TUI_SCREENSHOT_THEME` names another theme than the default the
    // way `theme` does in `config.toml`.
    let theme = std::env::var("MP_TUI_SCREENSHOT_THEME").unwrap_or_default();
    let theme = crate::theme::Theme::by_name(&theme)
        .unwrap_or_else(|| panic!("MP_TUI_SCREENSHOT_THEME: no theme {theme:?}"));
    let _theme = crate::theme::test_theme::PinnedTheme::set(theme.at_depth(depth));
    // `$MP_TUI_SCREENSHOT_GLYPHS` names the icon set the way `glyphs` does
    // in `config.toml`: `plain` for a terminal without a Nerd Font, the Nerd
    // Font icons when unset (PERSO-429).
    let set = std::env::var("MP_TUI_SCREENSHOT_GLYPHS").unwrap_or_default();
    let set = glyphs::GlyphSet::by_name(&set)
        .unwrap_or_else(|| panic!("MP_TUI_SCREENSHOT_GLYPHS: no glyph set {set:?}"));
    let _glyphs = glyphs::test_glyphs::PinnedGlyphs::set(set);
    let mut app = frame_app();
    let buffer = render_buffer(&mut app, width, height);
    std::fs::write(&out, html(&buffer, &fonts)).expect("the page is written");
}
