//! The email list builds only the rows its pane shows: a frame's cost does
//! not grow with the mailbox, and the windowed build draws every frame cell
//! for cell as the full build of every row did.

use std::sync::Arc;

use ratatui::buffer::Buffer;

use super::golden_frames::{email, mail_fixture, render_buffer, text_rows};
use super::list::FULL_BUILD;
use crate::app::{App, ConvHeader, ConvRole, EmailEntry, EntryKey, MessageRef};

/// A conversation header of `count` messages, open or closed.
fn header(row: i64, thread: &str, count: u64, expanded: bool) -> EmailEntry {
    let mut e = email(
        row,
        &format!("Sender {row} <s{row}@example.org>"),
        &format!("Thread {thread} about the formwork pour"),
        "2026-07-28",
        row % 3 == 0,
        row % 7 == 0,
        false,
    );
    e.conv = Some(ConvRole::Header(ConvHeader {
        thread_id: thread.to_string(),
        count,
        participants: vec!["Ada".into(), "Bob Builder".into()],
        member_ids: (0..count as i64)
            .map(|k| MessageRef::new(row * 100 + k))
            .collect(),
        date_display: "2026-07-28".into(),
        expanded,
        ..Default::default()
    }));
    e
}

/// An expanded member of `thread`, from the user or someone else.
fn member(row: i64, thread: &str, own: bool) -> EmailEntry {
    let mut e = email(
        row,
        &format!("Member {row} <m{row}@example.org>"),
        "Re: the formwork pour",
        "2026-07-27",
        true,
        false,
        false,
    );
    e.conv = Some(ConvRole::Member {
        thread_id: thread.to_string(),
        mailbox: if own { "sent" } else { "inbox" }.into(),
        own,
    });
    e
}

/// The golden-frame app with `rows` flat entries in place of its five, the
/// cursor on `cursor`.
fn flat_app(rows: usize, cursor: usize) -> App {
    let entries = (0..rows)
        .map(|i| {
            email(
                i as i64 + 1,
                &format!("Sender Number {i} <s{i}@example.org>"),
                &format!("Subject line of message {i} about the formwork pour \u{4f1a}\u{8b70}"),
                "2026-07-28",
                i % 3 == 0,
                i % 17 == 0,
                i % 29 == 0,
            )
        })
        .collect();
    with_entries(entries, cursor)
}

/// A conversation list: every fourth conversation open on its members (one
/// to four of them), the rest closed, so a window's edge falls on a header,
/// a member, a last member and a lone row as the cursor walks the list.
fn conversation_app(conversations: usize, cursor: usize) -> App {
    let mut entries = Vec::new();
    let mut row = 1;
    for c in 0..conversations {
        let thread = format!("<t{c}@example.org>");
        let members = c % 4 + 1;
        let open = c % 4 != 2;
        entries.push(header(row, &thread, members as u64 + 1, open));
        row += 1;
        if open {
            for m in 0..members {
                entries.push(member(row, &thread, m % 2 == 0));
                row += 1;
            }
        }
    }
    with_entries(entries, cursor)
}

fn with_entries(entries: Vec<EmailEntry>, cursor: usize) -> App {
    let mut app = mail_fixture();
    app.emails = Arc::new(entries);
    app.email_cache = vec![Some(Arc::clone(&app.emails)), None, None, None];
    app.rebuild_visible();
    app.list_index = cursor.min(app.visible.len().saturating_sub(1));
    app
}

/// `app` drawn by the full build of every row, the list's builder before the
/// windowed one, and by the windowed build.
fn both_builds(app: &mut App, width: u16, height: u16) -> (Buffer, Buffer) {
    FULL_BUILD.set(true);
    let full = render_buffer(app, width, height);
    FULL_BUILD.set(false);
    let windowed = render_buffer(app, width, height);
    (full, windowed)
}

#[track_caller]
fn assert_same_frame(app: &mut App, width: u16, height: u16, state: &str) {
    let (full, windowed) = both_builds(app, width, height);
    assert!(
        full == windowed,
        "{state}: the windowed frame differs from the full build\n--- full\n{}\n--- windowed\n{}",
        text_rows(&full),
        text_rows(&windowed)
    );
}

/// The rows a frame builds are bounded by the pane's height, at a mailbox
/// of 5,000 rows as at one of 50,000, with the cursor at either end and in
/// the middle.
#[test]
fn a_frame_builds_no_more_rows_than_the_pane_shows() {
    for rows in [5_000, 50_000] {
        for cursor in [0, rows / 2, rows - 1] {
            let mut app = flat_app(rows, cursor);
            render_buffer(&mut app, 200, 50);
            let shown = usize::from(app.list_viewport_rows);
            assert!(shown > 0 && shown < 50, "a pane of {shown} rows");
            assert_eq!(
                super::list_rows_built(),
                shown,
                "{rows} rows, cursor on {cursor}: the frame built more rows than the {shown} the pane shows"
            );
        }
    }
}

/// A long flat list at its top, in its middle and at its end, and every
/// cursor position across the first two pages, where the scroll starts.
#[test]
fn a_long_list_draws_the_same_frame_windowed() {
    let rows = 500;
    let mut cursors: Vec<usize> = (0..100).collect();
    cursors.extend([rows / 2, rows - 47, rows - 2, rows - 1]);
    for cursor in cursors {
        let mut app = flat_app(rows, cursor);
        assert_same_frame(&mut app, 200, 50, &format!("cursor on row {cursor}"));
    }
}

/// A list shorter than the pane, and an empty one.
#[test]
fn a_short_list_and_an_empty_one_draw_the_same_frame_windowed() {
    for cursor in 0..5 {
        let mut app = flat_app(5, cursor);
        assert_same_frame(&mut app, 200, 50, &format!("five rows, cursor on {cursor}"));
    }
    let mut app = flat_app(0, 0);
    assert_same_frame(&mut app, 200, 50, "an empty list");
    let mut app = flat_app(47, 46);
    assert_same_frame(&mut app, 200, 50, "a list one row longer than the pane");
}

/// After a resize the window follows the new height and layout: the same
/// app drawn tall, then short, then narrow enough for the narrow row layout,
/// then on a pane too small for any row.
#[test]
fn a_resized_list_draws_the_same_frame_windowed() {
    let mut app = flat_app(300, 120);
    for (width, height) in [
        (200, 50),
        (120, 30),
        (200, 50),
        (80, 24),
        (60, 12),
        (200, 8),
        (200, 4),
    ] {
        assert_same_frame(&mut app, width, height, &format!("{width}x{height}"));
    }
}

/// A selection of several rows, on screen and off it, turns the checkbox
/// column on.
#[test]
fn a_selection_draws_the_same_frame_windowed() {
    let mut app = flat_app(400, 200);
    for row in [3, 190, 195, 199, 200, 201, 350] {
        app.selection.insert(EntryKey::Msg(MessageRef::new(row)));
    }
    assert_same_frame(&mut app, 200, 50, "a selection around the cursor");
    app.list_index = 0;
    assert_same_frame(&mut app, 200, 50, "a selection mostly off the pane");
}

/// Conversations open and closed: every cursor position, so each edge of
/// the window falls on a header, on a member whose conversation goes on
/// past the edge, on a last member and on a lone row.
#[test]
fn conversations_draw_the_same_frame_windowed() {
    let app = conversation_app(60, 0);
    let len = app.visible.len();
    assert!(len > 120, "{len} rows");
    for cursor in 0..len {
        let mut app = conversation_app(60, cursor);
        assert_same_frame(&mut app, 200, 50, &format!("cursor on row {cursor}"));
    }
}

/// Date groups (PERSO-429): a list three days to the day from the frame's
/// Friday back, so every group from `today` to `older` has its heading, and
/// a window's edge falls on a heading, under one and between two groups as
/// the cursor walks the list; a frame still builds no more lines than the
/// pane shows.
#[test]
fn date_groups_draw_the_same_frame_windowed() {
    let rows = 200;
    let grouped = |cursor: usize| {
        let friday = chrono::NaiveDate::from_ymd_opt(2026, 7, 31).unwrap();
        let entries = (0..rows)
            .map(|i| {
                let day = friday - chrono::Days::new(i as u64 / 3);
                email(
                    i as i64 + 1,
                    &format!("Sender Number {i} <s{i}@example.org>"),
                    &format!("Subject line of message {i}"),
                    &day.format("%Y-%m-%d").to_string(),
                    i % 3 == 0,
                    false,
                    false,
                )
            })
            .collect();
        with_entries(entries, cursor)
    };
    let labels = ["today", "yesterday", "this week", "last week", "older"];
    let mut seen = [false; 5];
    let mut cursors: Vec<usize> = (0..80).collect();
    cursors.extend([rows / 2, rows - 1]);
    for cursor in cursors {
        let mut app = grouped(cursor);
        assert_same_frame(&mut app, 200, 50, &format!("cursor on row {cursor}"));
        let text = text_rows(&render_buffer(&mut app, 200, 50));
        assert_eq!(
            super::list_rows_built(),
            usize::from(app.list_viewport_rows),
            "cursor on {cursor}: a frame builds the lines the pane shows"
        );
        for (label, seen) in labels.iter().zip(seen.iter_mut()) {
            *seen |= text.contains(&format!("{label} \u{2500}"));
        }
    }
    assert_eq!(seen, [true; 5], "every group's heading shows on some page");
}

/// A search narrows the list: the window is over the hits, not the mailbox.
#[test]
fn a_search_result_list_draws_the_same_frame_windowed() {
    let mut app = flat_app(2_000, 0);
    app.search_query = "message 1".into();
    app.rebuild_visible();
    let hits = app.visible.len();
    assert!(hits > 100 && hits < 2_000, "{hits} hits");
    for cursor in [0, 30, hits / 2, hits - 1] {
        app.list_index = cursor;
        assert_same_frame(&mut app, 200, 50, &format!("hit {cursor} of {hits}"));
    }
}
