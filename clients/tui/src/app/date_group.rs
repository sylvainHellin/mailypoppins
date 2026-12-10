//! The date groups of the mail list (PERSO-429): `today`, `yesterday`,
//! `this week`, `last week` and `older`, derived on the client from a row's
//! `date_sort` key against the local date, the clock passed in, so the list
//! draws a heading line where the group changes.

use chrono::{DateTime, Datelike, Days, NaiveDateTime, Utc};

use super::{App, MailboxKind, Tz};

/// The day group a list row falls in, newest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DateGroup {
    /// Today, and a date after today, which a newest-first list puts on top.
    Today,
    Yesterday,
    /// From the Monday of today's week to the day before yesterday.
    ThisWeek,
    /// The seven days before this week's Monday.
    LastWeek,
    /// Every earlier day, and a row without a date, which every order lists
    /// last.
    Older,
}

impl DateGroup {
    /// The heading the list draws above the group.
    pub fn label(self) -> &'static str {
        match self {
            DateGroup::Today => "today",
            DateGroup::Yesterday => "yesterday",
            DateGroup::ThisWeek => "this week",
            DateGroup::LastWeek => "last week",
            DateGroup::Older => "older",
        }
    }
}

/// The group of a row dated `date_sort` (the sort key, UTC
/// `%Y-%m-%dT%H:%M:%S`), its day read in `zone` against `now`. Yesterday
/// wins over the week, so on a Monday the Sunday before reads `yesterday`;
/// weeks start on Monday.
pub fn date_group(date_sort: &str, now: DateTime<Utc>, zone: Tz) -> DateGroup {
    let Some(at) = date_sort
        .get(..19)
        .and_then(|key| NaiveDateTime::parse_from_str(key, "%Y-%m-%dT%H:%M:%S").ok())
    else {
        return DateGroup::Older;
    };
    let day = at.and_utc().with_timezone(&zone).date_naive();
    let today = now.with_timezone(&zone).date_naive();
    let monday = today - Days::new(u64::from(today.weekday().num_days_from_monday()));
    if day >= today {
        DateGroup::Today
    } else if today.pred_opt() == Some(day) {
        DateGroup::Yesterday
    } else if day >= monday {
        DateGroup::ThisWeek
    } else if day >= monday - Days::new(7) {
        DateGroup::LastWeek
    } else {
        DateGroup::Older
    }
}

impl App {
    /// Whether the list draws date groups: its rows are in `date_sort`
    /// order, which every mailbox listing is but Drafts, listed by when each
    /// draft was created.
    pub fn list_grouped_by_date(&self) -> bool {
        self.active_kind() != MailboxKind::Drafts
    }

    /// The group whose heading stands above row `row` of `visible`, `None`
    /// when the row opens no group: it is in the group of the row above it,
    /// it is an expanded member (members go with their header), or the list
    /// is not grouped. Reads back over the members above the row only, so a
    /// windowed frame asks it for the rows it draws without walking the list.
    pub fn list_heading(&self, row: usize, now: DateTime<Utc>, zone: Tz) -> Option<DateGroup> {
        if !self.list_grouped_by_date() {
            return None;
        }
        let entry = |row: usize| self.visible.get(row).and_then(|&i| self.emails.get(i));
        let email = entry(row)?;
        if email.member_mailbox().is_some() {
            return None;
        }
        let group = date_group(email.list_date_sort(), now, zone);
        // The row above, past the members of an expanded conversation to
        // their header.
        let above = (0..row)
            .rev()
            .filter_map(entry)
            .find(|e| e.member_mailbox().is_none());
        match above {
            Some(above) if date_group(above.list_date_sort(), now, zone) == group => None,
            _ => Some(group),
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn berlin() -> Tz {
        "Europe/Berlin".parse().unwrap()
    }

    /// Thursday 10 December 2026, 15:00 in Berlin.
    fn thursday() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 10, 14, 0, 0).unwrap()
    }

    #[test]
    fn a_day_reads_today_from_local_midnight() {
        // 23:00 UTC on the 9th is midnight on the 10th in Berlin.
        assert_eq!(
            date_group("2026-12-09T23:00:00", thursday(), berlin()),
            DateGroup::Today
        );
        assert_eq!(
            date_group("2026-12-09T22:59:59", thursday(), berlin()),
            DateGroup::Yesterday
        );
        assert_eq!(
            date_group("2026-12-10T13:59:00", thursday(), berlin()),
            DateGroup::Today
        );
    }

    #[test]
    fn the_week_starts_on_monday() {
        let group = |d: &str| date_group(d, thursday(), berlin());
        assert_eq!(group("2026-12-08T10:00:00"), DateGroup::ThisWeek, "Tuesday");
        assert_eq!(group("2026-12-07T10:00:00"), DateGroup::ThisWeek, "Monday");
        // 23:30 UTC on Sunday the 6th is already Monday the 7th in Berlin.
        assert_eq!(group("2026-12-06T23:30:00"), DateGroup::ThisWeek);
        assert_eq!(group("2026-12-06T22:30:00"), DateGroup::LastWeek);
        assert_eq!(group("2026-12-06T10:00:00"), DateGroup::LastWeek, "Sunday");
        assert_eq!(
            group("2026-11-30T10:00:00"),
            DateGroup::LastWeek,
            "Monday before"
        );
        assert_eq!(
            group("2026-11-29T10:00:00"),
            DateGroup::Older,
            "Sunday before"
        );
    }

    #[test]
    fn on_a_monday_the_sunday_before_reads_yesterday() {
        let monday = Utc.with_ymd_and_hms(2026, 12, 7, 9, 0, 0).unwrap();
        let group = |d: &str| date_group(d, monday, berlin());
        assert_eq!(group("2026-12-06T10:00:00"), DateGroup::Yesterday);
        assert_eq!(
            group("2026-12-05T10:00:00"),
            DateGroup::LastWeek,
            "Saturday"
        );
        assert_eq!(group("2026-11-30T10:00:00"), DateGroup::LastWeek);
        assert_eq!(group("2026-11-29T10:00:00"), DateGroup::Older);
    }

    #[test]
    fn a_week_runs_on_across_the_new_year() {
        // Friday 1 January 2027; its week started on Monday 28 December 2026.
        let new_year = Utc.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap();
        let group = |d: &str| date_group(d, new_year, berlin());
        assert_eq!(group("2026-12-31T12:00:00"), DateGroup::Yesterday);
        assert_eq!(group("2026-12-28T12:00:00"), DateGroup::ThisWeek);
        assert_eq!(group("2026-12-21T12:00:00"), DateGroup::LastWeek);
        assert_eq!(group("2026-12-20T12:00:00"), DateGroup::Older);
        assert_eq!(
            date_group("2025-12-10T12:00:00", thursday(), berlin()),
            DateGroup::Older,
            "the same day a year before"
        );
    }

    #[test]
    fn the_zone_decides_the_day_east_and_west_of_utc() {
        // 23:30 UTC on the 10th: the 11th in Berlin and Tokyo, still the
        // 10th in New York.
        let late = Utc.with_ymd_and_hms(2026, 12, 10, 23, 30, 0).unwrap();
        let at_ten = "2026-12-10T10:00:00";
        assert_eq!(date_group(at_ten, late, berlin()), DateGroup::Yesterday);
        let tokyo: Tz = "Asia/Tokyo".parse().unwrap();
        assert_eq!(date_group(at_ten, late, tokyo), DateGroup::Yesterday);
        let new_york: Tz = "America/New_York".parse().unwrap();
        assert_eq!(date_group(at_ten, late, new_york), DateGroup::Today);
        // 02:00 UTC on the 10th is 21:00 on the 9th in New York.
        assert_eq!(
            date_group("2026-12-10T02:00:00", late, new_york),
            DateGroup::Yesterday
        );
        // 16:00 UTC on the 9th is 01:00 on the 10th in Tokyo.
        let tokyo_noon = Utc.with_ymd_and_hms(2026, 12, 10, 3, 0, 0).unwrap();
        assert_eq!(
            date_group("2026-12-09T16:00:00", tokyo_noon, tokyo),
            DateGroup::Today
        );
    }

    #[test]
    fn a_future_date_joins_today_and_no_date_older() {
        assert_eq!(
            date_group("2026-12-24T10:00:00", thursday(), berlin()),
            DateGroup::Today
        );
        assert_eq!(date_group("", thursday(), berlin()), DateGroup::Older);
        assert_eq!(
            date_group("garbage", thursday(), berlin()),
            DateGroup::Older
        );
    }

    #[test]
    fn the_labels_are_the_figures() {
        let labels: Vec<_> = [
            DateGroup::Today,
            DateGroup::Yesterday,
            DateGroup::ThisWeek,
            DateGroup::LastWeek,
            DateGroup::Older,
        ]
        .map(DateGroup::label)
        .into();
        assert_eq!(
            labels,
            ["today", "yesterday", "this week", "last week", "older"]
        );
    }

    fn dated(row: i64, date_sort: &str) -> crate::app::EmailEntry {
        let mut e = crate::ui::golden_frames::email(
            row,
            "Ada <ada@example.org>",
            "Subject",
            "2026-12-10",
            true,
            false,
            false,
        );
        e.date_sort = date_sort.to_string();
        e
    }

    fn app_of(entries: Vec<crate::app::EmailEntry>) -> App {
        let mut app = crate::ui::golden_frames::mail_fixture();
        app.emails = std::sync::Arc::new(entries);
        app.email_cache = vec![Some(std::sync::Arc::clone(&app.emails)), None, None, None];
        app.rebuild_visible();
        app
    }

    /// A heading before the first row of each group and none inside one.
    #[test]
    fn a_heading_opens_each_group_and_none_stands_inside_one() {
        let app = app_of(vec![
            dated(1, "2026-12-10T09:00:00"),
            dated(2, "2026-12-10T08:00:00"),
            dated(3, "2026-12-09T09:00:00"),
            dated(4, "2026-12-08T09:00:00"),
            dated(5, "2026-12-07T09:00:00"),
            dated(6, "2026-11-02T09:00:00"),
        ]);
        let headings: Vec<_> = (0..6)
            .map(|row| app.list_heading(row, thursday(), berlin()))
            .collect();
        assert_eq!(
            headings,
            [
                Some(DateGroup::Today),
                None,
                Some(DateGroup::Yesterday),
                Some(DateGroup::ThisWeek),
                None,
                Some(DateGroup::Older),
            ]
        );
    }

    /// An expanded member never opens a group, even dated in another one;
    /// the row after the members compares with their header.
    #[test]
    fn members_go_with_their_header() {
        let thread = "<t@example.org>";
        let mut header = dated(1, "2026-12-10T09:00:00");
        header.conv = Some(crate::app::ConvRole::Header(crate::app::ConvHeader {
            thread_id: thread.into(),
            count: 3,
            date_sort: "2026-12-10T09:00:00".into(),
            expanded: true,
            ..Default::default()
        }));
        let member = |row, date: &str| {
            let mut e = dated(row, date);
            e.conv = Some(crate::app::ConvRole::Member {
                thread_id: thread.into(),
                mailbox: "inbox".into(),
                own: false,
            });
            e
        };
        let app = app_of(vec![
            header,
            member(2, "2026-12-10T09:00:00"),
            member(3, "2026-11-01T09:00:00"),
            dated(4, "2026-12-10T07:00:00"),
            dated(5, "2026-12-09T07:00:00"),
        ]);
        let headings: Vec<_> = (0..5)
            .map(|row| app.list_heading(row, thursday(), berlin()))
            .collect();
        assert_eq!(
            headings,
            [
                Some(DateGroup::Today),
                None,
                None,
                None,
                Some(DateGroup::Yesterday)
            ]
        );
    }

    /// Drafts are listed by when each was created, so they draw no groups.
    #[test]
    fn drafts_draw_no_groups() {
        let mut app = app_of(vec![
            dated(1, "2026-12-10T09:00:00"),
            dated(2, "2026-11-02T09:00:00"),
        ]);
        app.active_mailbox = 1;
        assert!(!app.list_grouped_by_date());
        assert_eq!(app.list_heading(0, thursday(), berlin()), None);
        assert_eq!(app.list_heading(1, thursday(), berlin()), None);
    }
}
