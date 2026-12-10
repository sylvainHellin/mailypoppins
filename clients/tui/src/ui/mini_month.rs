//! The calendar's mini-month (PERSO-429): the month of the view's anchor in
//! a small card at the top of the wide tier's left column. Monday comes
//! first; the week the view shows sits on the `soft` fill with its days in
//! `text`, the month's other days are `text_muted`, the days of the months
//! around it `text_faint`, and today is in `signal`, bold and underlined.
//!
//! [`month_weeks`] is the pure part, the weeks of the month as dates and
//! flags; [`render_mini_month`] draws them.

use chrono::{Datelike, Days, Months, NaiveDate};
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::Frame;

use super::super::theme;
use super::widgets::card;

/// Rows of the mini-month card: its frame and padding, the weekday header
/// and five weeks. A month spread over six weeks takes the bottom padding
/// row, so the card keeps its height and what sits under it stays put.
pub(super) const MINI_MONTH_HEIGHT: u16 = 10;

/// The weekday header, each name over its two-cell day number.
pub(super) const WEEKDAYS: &str = "Mo Tu We Th Fr Sa Su";

/// One day of the mini-month.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MonthDay {
    pub date: NaiveDate,
    /// The day is in the anchor's month, not in one around it.
    pub in_month: bool,
    pub today: bool,
}

/// One week row of the mini-month, Monday first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MonthWeek {
    pub days: [MonthDay; 7],
    /// The week holds the anchor: the week the view shows.
    pub shown: bool,
}

/// The card's title: the anchor's month and year, lower case.
pub(super) fn month_title(anchor: NaiveDate) -> String {
    anchor.format("%B %Y").to_string().to_lowercase()
}

/// The Monday that opens `day`'s week.
fn monday_of(day: NaiveDate) -> NaiveDate {
    day - Days::new(u64::from(day.weekday().num_days_from_monday()))
}

/// The weeks of the anchor's month, from the one holding its first day to
/// the one holding its last: four to six of them.
pub(super) fn month_weeks(anchor: NaiveDate, today: NaiveDate) -> Vec<MonthWeek> {
    let first = anchor.with_day(1).unwrap_or(anchor);
    let last = first
        .checked_add_months(Months::new(1))
        .and_then(|next| next.pred_opt())
        .unwrap_or(first);
    let shown = monday_of(anchor);
    let month = (anchor.year(), anchor.month());
    let mut weeks = Vec::new();
    let mut monday = monday_of(first);
    while monday <= last {
        let days = std::array::from_fn(|i| {
            let date = monday + Days::new(i as u64);
            MonthDay {
                date,
                in_month: (date.year(), date.month()) == month,
                today: date == today,
            }
        });
        weeks.push(MonthWeek {
            days,
            shown: monday == shown,
        });
        monday = monday + Days::new(7);
    }
    weeks
}

/// The style of one day number.
fn day_style(day: MonthDay, shown: bool) -> Style {
    let t = theme::active();
    if day.today {
        return Style::default()
            .fg(t.signal)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
    }
    let fg = if !day.in_month {
        t.text_faint
    } else if shown {
        t.text
    } else {
        t.text_muted
    };
    Style::default().fg(fg)
}

/// Draw the mini-month card of `anchor`'s month into `area`: the weekday
/// header on the first row inside the padding, a week a row under it, each
/// day number two cells wide and one cell apart.
pub(super) fn render_mini_month(
    frame: &mut Frame,
    area: Rect,
    anchor: NaiveDate,
    today: NaiveDate,
) {
    let block = card(&month_title(anchor), false, None);
    let text = block.inner(area);
    frame.render_widget(block, area);
    // Inside the frame: the shown week's fill spans the padding too, and a
    // sixth week takes the bottom padding row.
    let framed = area.inner(Margin::new(1, 1));
    if text.width == 0 || text.height == 0 {
        return;
    }
    let t = theme::active();
    let buf = frame.buffer_mut();
    let width = text.width as usize;
    buf.set_stringn(
        text.x,
        text.y,
        WEEKDAYS,
        width,
        Style::default().fg(t.text_faint),
    );
    for (row, week) in month_weeks(anchor, today).iter().enumerate() {
        let y = text.y + 1 + row as u16;
        if y >= framed.bottom() {
            break;
        }
        if week.shown {
            buf.set_style(
                Rect {
                    y,
                    height: 1,
                    ..framed
                },
                Style::default().bg(t.soft),
            );
        }
        for (column, day) in week.days.iter().enumerate() {
            let x = text.x + 3 * column as u16;
            if x >= text.right() {
                break;
            }
            let room = (text.right() - x) as usize;
            buf.set_stringn(
                x,
                y,
                format!("{:>2}", day.date.day()),
                room,
                day_style(*day, week.shown),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::style::Modifier;
    use ratatui::Terminal;

    use super::super::super::theme;
    use super::super::golden_frames::pin_theme;
    use super::*;

    fn day(raw: &str) -> NaiveDate {
        raw.parse().unwrap()
    }

    /// The mini-month alone in a 24-cell column, as the wide tier draws it.
    fn draw(anchor: &str, today: &str) -> Buffer {
        pin_theme();
        let mut terminal = Terminal::new(TestBackend::new(24, MINI_MONTH_HEIGHT)).unwrap();
        terminal
            .draw(|frame| render_mini_month(frame, frame.area(), day(anchor), day(today)))
            .unwrap();
        terminal.backend().buffer().clone()
    }

    fn line(buf: &Buffer, y: u16) -> String {
        (0..buf.area.width)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect()
    }

    fn dump(buf: &Buffer) -> String {
        (0..buf.area.height)
            .map(|y| line(buf, y))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The cells `x..x + len` of row `y` as text.
    fn cells(buf: &Buffer, x: u16, y: u16, len: u16) -> String {
        (x..x + len).map(|x| buf[(x, y)].symbol()).collect()
    }

    /// The cell where `text` starts, searching row by row, one char a cell.
    fn find(buf: &Buffer, text: &str) -> (u16, u16) {
        let len = text.chars().count() as u16;
        (0..buf.area.height)
            .find_map(|y| {
                (0..=buf.area.width - len)
                    .find(|&x| cells(buf, x, y, len) == text)
                    .map(|x| (x, y))
            })
            .unwrap_or_else(|| panic!("no {text:?} in\n{}", dump(buf)))
    }

    /// December 2026 starts on a Tuesday: the first row opens on Monday
    /// 30 November, which is not of the month, and five rows hold it.
    #[test]
    fn december_2026_starts_under_tuesday_in_five_weeks() {
        let weeks = month_weeks(day("2026-12-10"), day("2026-12-10"));
        assert_eq!(weeks.len(), 5);
        let first = &weeks[0].days;
        assert_eq!(first[0].date, day("2026-11-30"));
        assert!(!first[0].in_month);
        assert_eq!(first[1].date, day("2026-12-01"));
        assert!(first[1].in_month);
        assert_eq!(weeks[4].days[6].date, day("2027-01-03"));
        assert!(!weeks[4].days[6].in_month);
        assert_eq!(month_title(day("2026-12-10")), "december 2026");
    }

    /// Six rows only for a month that needs them: August 2026 starts on a
    /// Saturday and ends on a Monday; February 2027 fills four exactly.
    #[test]
    fn a_month_takes_as_many_rows_as_its_weeks() {
        let today = day("2026-12-10");
        assert_eq!(month_weeks(day("2026-08-15"), today).len(), 6);
        assert_eq!(month_weeks(day("2027-02-15"), today).len(), 4);
        assert_eq!(month_weeks(day("2026-11-15"), today).len(), 6);
    }

    /// The drawn card: the month in its title, `Mo` to `Su` on the first
    /// row, 1 December under `Tu`.
    #[test]
    fn the_card_draws_the_weekdays_and_the_first_under_tuesday() {
        let buf = draw("2026-12-10", "2026-12-10");
        assert!(line(&buf, 0).contains("december 2026"), "{}", dump(&buf));
        let header = find(&buf, WEEKDAYS);
        assert_eq!(header, (2, 2), "{}", dump(&buf));
        let (x, y) = (header.0, header.1 + 1);
        assert_eq!(cells(&buf, x + 3, y, 2), " 1", "{}", dump(&buf));
        assert_eq!(cells(&buf, x, y, 2), "30", "{}", dump(&buf));
        // Five weeks leave the padding row above the bottom frame empty.
        assert_eq!(line(&buf, 8).trim_matches(['│', ' ']), "", "{}", dump(&buf));
    }

    /// A six-week month takes the bottom padding row: the week of Monday
    /// 31 August 2026 is the row just above the frame.
    #[test]
    fn a_six_week_month_fills_the_padding_row() {
        let buf = draw("2026-08-15", "2026-12-10");
        assert_eq!(find(&buf, "31  1  2  3").1, 8, "{}", dump(&buf));
    }

    /// The anchor's week sits on the `soft` fill across the card, today is
    /// `signal`, bold and underlined, the shown week's days `text`, the
    /// month's other days `text_muted` and 30 November `text_faint`.
    #[test]
    fn the_shown_week_today_and_other_months_are_drawn_apart() {
        let buf = draw("2026-12-07", "2026-12-10");
        let t = theme::active();
        let (x7, y7) = find(&buf, " 7  8");
        for x in 1..23 {
            assert_eq!(buf[(x, y7)].bg, t.soft, "cell {x} of the shown week");
        }
        let (_, y14) = find(&buf, "14 15");
        assert_ne!(buf[(1, y14)].bg, t.soft, "another week");

        let ten = (x7 + 9, y7);
        assert_eq!(buf[ten].symbol(), "1");
        for cell in [ten, (ten.0 + 1, ten.1)] {
            assert_eq!(buf[cell].fg, t.signal);
            assert!(buf[cell].modifier.contains(Modifier::BOLD));
            assert!(buf[cell].modifier.contains(Modifier::UNDERLINED));
        }
        // The space before today is not underlined.
        assert!(!buf[(ten.0 - 1, ten.1)]
            .modifier
            .contains(Modifier::UNDERLINED));

        assert_eq!(buf[(x7 + 1, y7)].fg, t.text, "7 December, shown week");
        assert_eq!(buf[(x7 + 1, y14)].fg, t.text_muted, "14 December");
        let (x30, y30) = find(&buf, "30  1");
        assert_eq!(buf[(x30, y30)].fg, t.text_faint, "30 November");
        assert_ne!(t.text_faint, t.text_muted);
        let header = find(&buf, WEEKDAYS);
        assert_eq!(buf[header].fg, t.text_faint);
    }
}
