//! The website's TUI screenshot (PERSO-187), drawn by the real view code on
//! the frozen fixture of [`super::golden_frames`], so no real mail is in it.
//!
//! `scripts/tui-screenshot.sh` runs [`website_screenshot_html`], which writes
//! the frame as an HTML page of coloured cells in the fonts the website and
//! the desktop terminal ship, and captures the page with headless Chromium.

use std::fmt::Write as _;
use std::sync::Arc;

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};

use super::golden_frames::{calendar_event, email, mailbox, render_buffer, timed};
use crate::app::{AccountState, App, MailboxKind, NoteCounts};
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

/// Jane's reply in the frames `quoted` and `quoted-open`: a short answer
/// over the letter it quotes, which the reader folds (PERSO-429).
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

/// The frame: an account with a few mailboxes, a busy inbox, the cursor on an
/// unread letter whose body shows on the right.
fn demo_app() -> App {
    let mut app = App::default_for_tests();
    app.account_config.name = "poppins".to_string();
    app.account_config.default_from = "Mary Poppins <mary@poppins.example>".to_string();
    // One account, open, whose last sync went through, for the sync pill.
    let mut account = AccountState::new(app.account_config.clone());
    account.opening = false;
    account.sync_health = SyncHealth::Ok {
        at: chrono::Local::now(),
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
    app.mailbox_counts = vec![12, 2, 366, 1284];
    let rows: [(&str, &str, &str, bool, bool); 12] = [
        (
            "George Banks <george@banks.example>",
            "Q3 household ledger",
            "2026-11-30",
            false,
            true,
        ),
        (
            "Bert <bert@cherrytree.example>",
            "Chalk pictures for Saturday's fair",
            "2026-11-30",
            false,
            false,
        ),
        (
            "Admiral Boom <boom@cherrytree.example>",
            "The cannon fires at eight sharp, as always",
            "2026-11-29",
            true,
            false,
        ),
        (
            "Jane Banks <jane@banks.example>",
            "Re: The kite needs a new tail",
            "2026-11-29",
            false,
            false,
        ),
        (
            "Uncle Albert <albert@laughing.example>",
            "Tea on the ceiling, Sunday?",
            "2026-11-28",
            true,
            false,
        ),
        (
            "Ellen <ellen@cherrytree.example>",
            "Re: Sugar order for the nursery",
            "2026-11-27",
            true,
            true,
        ),
        (
            "Bank of England <noreply@boe.example>",
            "Your statement for November",
            "2026-11-26",
            true,
            true,
        ),
        (
            "Mrs Brill <brill@cherrytree.example>",
            "Kitchen inventory and the missing spoons",
            "2026-11-25",
            true,
            false,
        ),
        (
            "Winifred Banks <winifred@votes.example>",
            "Votes for Women: meeting minutes",
            "2026-11-24",
            true,
            true,
        ),
        (
            "Michael Banks <michael@banks.example>",
            "Tuppence a bag",
            "2026-11-22",
            true,
            false,
        ),
        (
            "Constable Jones <jones@police.example>",
            "Lost umbrella handed in at the station",
            "2026-11-20",
            true,
            false,
        ),
        (
            "Penguin Waiters <hello@penguins.example>",
            "Reservation confirmed: tea for four",
            "2026-11-18",
            true,
            false,
        ),
    ];
    let emails = rows
        .iter()
        .enumerate()
        .map(|(i, (from, subject, date, read, attached))| {
            email(i as i64 + 1, from, subject, date, *read, *attached, false)
        })
        .collect();
    app.emails = Arc::new(emails);
    app.email_cache = vec![Some(Arc::clone(&app.emails)), None, None, None];
    // The Inbox's unread letters, as `mailbox.list` counts them.
    app.mailbox_unread = vec![app.emails.iter().filter(|e| !e.read).count(), 0, 0, 0];
    app.rebuild_visible();
    app.list_index = 0;
    app.prime_preview_body(BODY);
    // The open letter is the third of five in its conversation, as the
    // cards mockup counts it; the other members sit outside the Inbox.
    app.prime_thread_position(1, &[101, 102, 1, 103, 104]);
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
    match frame {
        "" | "mail" => demo_app(),
        "contacts" => super::golden_frames::contacts_fixture(),
        "calendar" => super::golden_frames::calendar_fixture(),
        // The week grid with the clock on the fixture's Tuesday at 09:41,
        // so the now line shows; the pin lasts the test thread.
        "calendar-week" => {
            let now = "2026-08-04T07:41:00Z".parse().expect("a fixed instant");
            std::mem::forget(super::super::app::test_clock::PinnedNow::set(now));
            super::golden_frames::calendar_week_app()
        }
        // The mail view in an open conversation, the cursor on its middle
        // member, so the reader shows members above and below the open one.
        "conversation" => {
            let mut app = super::golden_frames::conversation_app();
            app.list_index = 3;
            app.prime_preview_body("Passt, ich schicke die Zahlen bis Freitag.");
            app
        }
        // The command palette over the mail view, `s` typed so the query,
        // its matches and the groups left show.
        "palette" => {
            let mut app = demo_app();
            app.overlay =
                super::super::app::Overlay::Palette(super::super::app::CommandPalette::new());
            app.handle_key(crossterm::event::KeyCode::Char('s').into());
            app
        }
        // The mail view on Jane's reply, the body focused, its quoted
        // letter folded or, after `T`, shown (PERSO-429).
        "quoted" | "quoted-open" => {
            let mut app = demo_app();
            app.list_index = 3;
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
        // The contacts view with the `g` leader pending.
        "contacts-leader" => {
            let mut app = super::golden_frames::contacts_fixture();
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
    let _now = crate::app::test_clock::PinnedNow::set("2026-11-30T16:00:00Z".parse().unwrap());
    let mut app = frame_named(frame);
    let buffer = render_buffer(&mut app, width, 44);
    super::golden_frames::row_text(&buffer, 43)
}

/// The open conversation at 160 columns keeps its place pill and still
/// hints `Esc Back`, the way back to the list (PERSO-429).
#[test]
fn the_conversation_frame_hints_esc_back_beside_its_place() {
    let row = status_line_of("conversation", 160);
    assert!(row.contains("[ 2 of 3 ]"), "{row}");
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
    // The evening of the demo's latest mail, so its list reads times,
    // `Yesterday` and weekdays (PERSO-429).
    let _now = crate::app::test_clock::PinnedNow::set("2026-11-30T16:00:00Z".parse().unwrap());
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
    let _theme = crate::theme::test_theme::PinnedTheme::set(
        crate::theme::Theme::mailypoppins().at_depth(depth),
    );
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
