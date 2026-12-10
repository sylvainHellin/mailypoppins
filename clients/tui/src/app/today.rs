//! The sidebar's today agenda (PERSO-429): the active account's timed events
//! of today in the Calendar view's zone, drawn at the foot of the Mail card.
//!
//! One `calendar.view` for the day, scoped to the active account, with its
//! `calendar.list` for the colours. The runner asks
//! [`App::refresh_today_if_due`] after each frame it draws, so the first read
//! follows the first frame that shows the account's list, and a read is due
//! again once the local date or the active account has moved;
//! `calendar.changed` reads the day again at once. A read that fails is
//! logged and leaves the section out, never an error on the screen.

use chrono::NaiveDate;

use super::calendar::{calendar_now, day_part, view_params, DayPart};
use super::{App, CalendarEvent, CalendarInfo};

/// What the sidebar's today agenda shows, see the module docs.
#[derive(Debug, Clone, Default)]
pub struct TodayAgenda {
    /// The account and the day the events are of, `None` until the first
    /// read.
    pub read_for: Option<(String, NaiveDate)>,
    /// The day's timed events that start on it, in start order.
    pub events: Vec<CalendarEvent>,
    /// The account's calendars, for each event's colour.
    pub calendars: Vec<CalendarInfo>,
}

impl App {
    /// The active account's timed events of today, empty when they were read
    /// for another account or not at all.
    pub fn today_events(&self) -> &[CalendarEvent] {
        match &self.today.read_for {
            Some((account, _)) if account == self.account_name() => &self.today.events,
            _ => &[],
        }
    }

    /// Today in the Calendar view's zone.
    fn today_date(&self) -> NaiveDate {
        calendar_now()
            .with_timezone(&self.calendar_view.zone)
            .date_naive()
    }

    /// Whether a read is due: there is a session, the active account's store
    /// is open, and the events were not read for it today.
    pub fn today_due(&self) -> bool {
        let open = self
            .accounts
            .get(self.active_account)
            .is_some_and(|account| !account.opening);
        if !open || self.session.is_none() {
            return false;
        }
        match &self.today.read_for {
            Some((account, day)) => account != self.account_name() || *day != self.today_date(),
            None => true,
        }
    }

    /// Read today's events when [`Self::today_due`] says so; true when it
    /// did, so the runner draws again.
    pub fn refresh_today_if_due(&mut self) -> bool {
        if !self.today_due() {
            return false;
        }
        self.read_today();
        true
    }

    /// `calendar.changed`: read the day again at once, once a first read was
    /// made; before it the first frame makes the read.
    pub(super) fn reread_today_if_read(&mut self) {
        if self.today.read_for.is_some() {
            self.read_today();
        }
    }

    /// One `calendar.list` and one `calendar.view` for the active account's
    /// day. A refusal is logged and lands as no events; the day still counts
    /// as read, so the next frame does not ask again.
    fn read_today(&mut self) {
        let account = self.account_name().to_string();
        let day = self.today_date();
        let zone = self.calendar_view.zone;
        let Some(queries) = self.queries() else {
            return;
        };
        let mut params = view_params(day, day, zone);
        params.accounts = Some(vec![account.clone()]);
        let calendars = super::super::queries::calendar_list(queries);
        let events = match super::super::queries::calendar_view(queries, &params) {
            Ok(view) => view.events,
            Err(e) => {
                log::warn!("[today] calendar.view of {account} on {day}: {e:#}");
                Vec::new()
            }
        };
        self.land_today(&account, day, events, calendars);
    }

    /// Land what `calendar.view` answered for `account` on `day`: the timed
    /// events that start on that day, in start order.
    pub fn land_today(
        &mut self,
        account: &str,
        day: NaiveDate,
        events: Vec<CalendarEvent>,
        calendars: Vec<CalendarInfo>,
    ) {
        let zone = self.calendar_view.zone;
        let mut timed: Vec<(chrono::DateTime<super::Tz>, CalendarEvent)> = events
            .into_iter()
            .filter_map(|event| match day_part(&event, day, zone)? {
                DayPart::Timed {
                    start,
                    from_before: false,
                    ..
                } => Some((start, event)),
                _ => None,
            })
            .collect();
        timed.sort_by_key(|(start, _)| *start);
        self.today = TodayAgenda {
            read_for: Some((account.to_string(), day)),
            events: timed.into_iter().map(|(_, event)| event).collect(),
            calendars: calendars
                .into_iter()
                .filter(|calendar| calendar.account == account)
                .collect(),
        };
    }
}
