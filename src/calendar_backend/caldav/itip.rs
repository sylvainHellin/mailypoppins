//! The iTIP messages mp mails for a CalDAV server that does not schedule
//! (PERSO-348).
//!
//! A server without `calendar-auto-schedule` tells nobody of a change, so a
//! write that would tell somebody owes the message a scheduling server
//! would send (RFC 6638 3.2), built from the resource as mp wrote it: its
//! `UID` and `SEQUENCE`, an occurrence named by its `RECURRENCE-ID` in the
//! form of the master's `DTSTART`.
//!
//! An invitation or an update is the resource itself under
//! `METHOD:REQUEST` (RFC 5546 3.2.2), less what is the user's alone: the
//! alarms, mp's transaction id, and the scheduling parameters, which RFC
//! 6638 7.3 keeps out of iTIP. A change to one occurrence sends its
//! override alone. A cancellation, the uninvitation of the attendees a
//! change drops and a reply are built by the organizer's and the
//! attendee's halves of the invitation mails ([`crate::invite`]), each fed
//! the event it is about as a `REQUEST`.

use anyhow::{anyhow, Context as _, Result};
use chrono_tz::Tz;

use super::event::{self, original_of, Me, Original, TRANSACTION_PROPERTY};
use super::ical::{Component, Property};
use super::write;
use crate::calendar_backend::Response;
use crate::invite::{ItipMessage, OrganizedInvite, Rsvp};

/// The scheduling parameters a client keeps out of iTIP (RFC 6638 7.3).
const SCHEDULE_PARAMS: [&str; 3] = ["SCHEDULE-AGENT", "SCHEDULE-STATUS", "SCHEDULE-FORCE-SEND"];

/// The events of `calendar` a message about `only` concerns: every one for
/// the whole event, else the override of that occurrence, or the master
/// that places it when there is none.
fn parts_about(calendar: &Component, only: Option<Original>, host: Tz) -> Vec<&Component> {
    let events = calendar.children("VEVENT");
    let Some(original) = only else {
        return events.collect();
    };
    let (master, overrides) = event::parts(calendar);
    let held = overrides
        .into_iter()
        .find(|part| original_of(part, host) == Some(original));
    held.or(master).into_iter().collect()
}

/// `calendar` as an iTIP message of `method`: its own properties, its
/// `VTIMEZONE`s and `parts`, each without what is the user's alone.
fn itip_calendar(calendar: &Component, parts: &[&Component], method: &str) -> Component {
    let mut out = Component::new("VCALENDAR");
    out.properties = calendar
        .properties
        .iter()
        .filter(|p| p.name != "METHOD")
        .cloned()
        .collect();
    out.properties.push(Property::new("METHOD", method));
    out.components
        .extend(calendar.children("VTIMEZONE").cloned());
    for part in parts {
        let mut part = (*part).clone();
        part.components.retain(|c| c.name != "VALARM");
        part.remove(TRANSACTION_PROPERTY);
        for property in part
            .properties
            .iter_mut()
            .filter(|p| p.name == "ORGANIZER" || p.name == "ATTENDEE")
        {
            for name in SCHEDULE_PARAMS {
                property.remove_param(name);
            }
        }
        out.components.push(part);
    }
    out
}

/// The addresses `parts` invite, the user's own left out, each once in the
/// order they first appear.
fn attendees(parts: &[&Component], me: &Me) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for address in parts
        .iter()
        .flat_map(|part| part.props("ATTENDEE"))
        .filter_map(Property::address)
    {
        if !me.is(&address) && !found.iter().any(|a| a.eq_ignore_ascii_case(&address)) {
            found.push(address);
        }
    }
    found
}

/// The `SEQUENCE` of `part`, 0 when it names none.
pub fn sequence_of(part: &Component) -> u32 {
    part.value("SEQUENCE")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0)
}

/// The invitation, or the update, of what `calendar` holds after a write:
/// the whole resource, or the override of the occurrence `only`, to the
/// attendees it names; `None` when it names none. `fresh` says it is the
/// first, which its body names.
pub fn request(
    calendar: &Component,
    only: Option<Original>,
    me: &Me,
    host: Tz,
    fresh: bool,
) -> Option<ItipMessage> {
    let parts = parts_about(calendar, only, host);
    let to = attendees(&parts, me);
    if to.is_empty() {
        return None;
    }
    let first = parts.first()?;
    let summary = first
        .text("SUMMARY")
        .unwrap_or_else(|| "(no subject)".to_string());
    let body = first.text("DESCRIPTION").unwrap_or_else(|| {
        if fresh {
            format!("Invitation: {summary}")
        } else {
            format!("The invitation to {summary} was updated.")
        }
    });
    Some(ItipMessage {
        subject: summary,
        to: Some(to.join(", ")),
        cc: None,
        body,
        ics: itip_calendar(calendar, &parts, "REQUEST").to_ics(),
    })
}

/// The event `part` of `calendar` as the invitation mails' organizer half
/// reads one it sent.
fn organized(calendar: &Component, part: &Component) -> Result<OrganizedInvite> {
    let request = itip_calendar(calendar, &[part], "REQUEST").to_ics();
    crate::invite::organized_from_ics(request.as_bytes())
        .context("reading the event as the invitation it is")
}

/// The `RECURRENCE-ID` that names the occurrence `original` of `calendar`:
/// its override's own when `part` is one, else one in the form of the
/// master's `DTSTART`, as an invitation mail's builders take it.
fn recurrence_id(
    calendar: &Component,
    part: &Component,
    original: Original,
    host: Tz,
) -> Result<icalendar::Property> {
    let property = match part.prop("RECURRENCE-ID") {
        Some(own) => own.clone(),
        None => {
            let (master, _) = event::parts(calendar);
            let master = master.ok_or_else(|| anyhow!("the resource holds no master event"))?;
            write::in_form_of(master, "RECURRENCE-ID", original, host)
        }
    };
    let mut converted = icalendar::Property::new("RECURRENCE-ID", &property.value);
    for (name, _) in &property.params {
        if let Some(value) = property.param(name) {
            converted.add_parameter(name, value);
        }
    }
    Ok(converted)
}

/// The cancellation of what `before` held, at `sequence`: of the whole
/// event, told to every attendee of the resource, or of the occurrence
/// `only`, told to the attendees of it, with the organizer's `comment`;
/// `None` when it names no attendee.
pub fn cancel(
    before: &Component,
    only: Option<Original>,
    sequence: u32,
    comment: Option<&str>,
    me: &Me,
    host: Tz,
) -> Result<Option<ItipMessage>> {
    let parts = parts_about(before, only, host);
    let to = attendees(&parts, me);
    let (master, _) = event::parts(before);
    let Some(part) = (match only {
        Some(_) => parts.first().copied(),
        None => master,
    }) else {
        return Ok(None);
    };
    if to.is_empty() {
        return Ok(None);
    }
    let mut invite = organized(before, part)?;
    invite.attendees = to;
    let rid = only
        .map(|original| recurrence_id(before, part, original, host))
        .transpose()?;
    crate::invite::cancel_message(&invite, sequence, rid.as_ref(), comment).map(Some)
}

/// The cancellation a change of `before` into `after` sends the attendees
/// it drops, of the whole event or of the occurrence `only`, at the
/// `SEQUENCE` the change raised; `None` when it drops nobody.
pub fn uninvite(
    before: &Component,
    after: &Component,
    only: Option<Original>,
    me: &Me,
    host: Tz,
) -> Result<Option<ItipMessage>> {
    let held = parts_about(before, only, host);
    let kept = attendees(&parts_about(after, only, host), me);
    let dropped: Vec<String> = attendees(&held, me)
        .into_iter()
        .filter(|address| !kept.iter().any(|k| k.eq_ignore_ascii_case(address)))
        .collect();
    let (master, _) = event::parts(before);
    let part = match only {
        Some(_) => held.first().copied(),
        None => master,
    };
    let (Some(part), false) = (part, dropped.is_empty()) else {
        return Ok(None);
    };
    let sequence = parts_about(after, only, host)
        .first()
        .map_or(0, |part| sequence_of(part));
    let invite = organized(before, part)?;
    let rid = only
        .map(|original| recurrence_id(before, part, original, host))
        .transpose()?;
    crate::invite::uninvite_message(&invite, sequence, rid.as_ref(), &dropped).map(Some)
}

/// The messages a change of `before` into `after` owes: the new version to
/// the attendees it names, then the cancellation to those it drops.
pub fn change(
    before: &Component,
    after: &Component,
    only: Option<Original>,
    me: &Me,
    host: Tz,
) -> Result<Vec<(ItipMessage, bool)>> {
    let mut owed = Vec::new();
    if let Some(update) = request(after, only, me, host, false) {
        owed.push((update, false));
    }
    if let Some(uninvite) = uninvite(before, after, only, me, host)? {
        owed.push((uninvite, true));
    }
    Ok(owed)
}

/// The user's reply to the organizer of what `calendar` holds after its
/// answer was written: to the whole event, or to the occurrence `only`,
/// which its `RECURRENCE-ID` names, at the organizer's `SEQUENCE`, with the
/// `comment` in its body.
pub fn reply(
    calendar: &Component,
    only: Option<Original>,
    me: &Me,
    host: Tz,
    response: Response,
    comment: Option<&str>,
) -> Result<ItipMessage> {
    let (master, _) = event::parts(calendar);
    let part = match only {
        Some(_) => parts_about(calendar, only, host).first().copied(),
        None => master,
    }
    .ok_or_else(|| anyhow!("the resource holds no event to answer"))?;
    let own = part
        .props("ATTENDEE")
        .filter_map(Property::address)
        .find(|address| me.is(address))
        .ok_or_else(|| anyhow!("the user is not among the attendees of this event"))?;
    let request = itip_calendar(calendar, &[part], "REQUEST").to_ics();
    let ctx = crate::invite::reply_context_from_ics(request.as_bytes())?;
    let rsvp = match response {
        Response::Accept => Rsvp::Accepted,
        Response::Tentative => Rsvp::Tentative,
        Response::Decline => Rsvp::Declined,
    };
    let ics = crate::invite::build_reply_ics(&ctx, &own, None, rsvp)?;
    let summary = ctx.summary.as_deref().unwrap_or("(no subject)");
    let mut body = format!("{}: {summary}", rsvp.body_verb());
    if let Some(comment) = comment.map(str::trim).filter(|c| !c.is_empty()) {
        body.push_str("\n\n");
        body.push_str(comment);
    }
    Ok(ItipMessage {
        subject: format!("{}: {summary}", rsvp.subject_verb()),
        to: Some(ctx.organizer.clone()),
        cc: None,
        body,
        ics,
    })
}
