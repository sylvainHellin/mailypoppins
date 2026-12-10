use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{self, Event, KeyEventKind};

use super::app::Message;

/// The idle tick: how long the loop waits for input when nothing else is
/// due, and the period of the status and spinner ticks.
pub const TICK_RATE: Duration = Duration::from_millis(250);

/// The idle clock behind the status and spinner ticks: a tick is due once
/// `TICK_RATE` has passed with no terminal input, so steady typing never
/// ticks, and the short polls taken while a preview read is out do not count
/// as idle ticks either.
pub struct IdleTick {
    since: Instant,
}

impl IdleTick {
    pub fn new(now: Instant) -> Self {
        Self { since: now }
    }

    /// How long the loop may wait for input before the tick is due.
    pub fn wait(&self, now: Instant) -> Duration {
        TICK_RATE.saturating_sub(now.saturating_duration_since(self.since))
    }

    /// Terminal input arrived: the idle wait starts again.
    pub fn input(&mut self, now: Instant) {
        self.since = now;
    }

    /// Whether the tick is due, restarting the wait when it is.
    pub fn due(&mut self, now: Instant) -> bool {
        let due = now.saturating_duration_since(self.since) >= TICK_RATE;
        if due {
            self.since = now;
        }
        due
    }
}

/// Wait up to `timeout` for one terminal event and convert it to an app
/// message.
///
/// `Ok(None)` means either that nothing arrived in time or that what arrived
/// is an event we do not model (a mouse move, a focus change, a paste); the
/// caller treats both as "idle".
pub fn poll_event_within(timeout: Duration) -> Result<Option<Message>> {
    next_event(timeout)
}

/// Take one *already queued* terminal event, without waiting (#0108).
///
/// This is the drain step of the coalescing loop in `run_loop`: a held `j`
/// delivers repeats faster than the loop can paint, so the pending backlog is
/// applied to the model first and painted once.
///
/// `Ok(None)` ends the drain. It means the queue is empty, or that the event
/// at its head is one we do not model, in which case the next blocking
/// `poll_event` picks up wherever this left off. Order is preserved: events
/// come off the single crossterm queue in arrival order, so a `Resize`
/// interleaved with keys stays where it was and a `pending_prefix` leader key
/// still sees its own follower next.
pub fn poll_pending_event() -> Result<Option<Message>> {
    next_event(Duration::ZERO)
}

fn next_event(timeout: Duration) -> Result<Option<Message>> {
    if event::poll(timeout)? {
        match event::read()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                return Ok(Some(Message::Key(key)));
            }
            Event::Resize(w, h) => {
                return Ok(Some(Message::Resize(w, h)));
            }
            _ => {}
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{IdleTick, TICK_RATE};

    #[test]
    fn steady_typing_never_ticks() {
        let start = Instant::now();
        let mut idle = IdleTick::new(start);
        // A key every 100 ms for 3 s: the status message and the spinner
        // stand still, as they did before the preview poll.
        for step in 1..=30u32 {
            let now = start + Duration::from_millis(100) * step;
            assert!(!idle.due(now), "ticked at {step}00 ms of steady typing");
            idle.input(now);
        }
    }

    #[test]
    fn a_quarter_second_without_input_ticks_once_and_restarts() {
        let start = Instant::now();
        let mut idle = IdleTick::new(start);
        assert!(!idle.due(start + TICK_RATE - Duration::from_millis(1)));
        assert!(idle.due(start + TICK_RATE));
        assert!(!idle.due(start + TICK_RATE + Duration::from_millis(1)));
        assert!(idle.due(start + TICK_RATE * 2));
    }

    #[test]
    fn input_restarts_the_idle_wait() {
        let start = Instant::now();
        let mut idle = IdleTick::new(start);
        let typed = start + Duration::from_millis(200);
        idle.input(typed);
        assert_eq!(idle.wait(typed), TICK_RATE);
        assert_eq!(
            idle.wait(typed + Duration::from_millis(100)),
            Duration::from_millis(150)
        );
        assert!(!idle.due(start + TICK_RATE));
        assert!(idle.due(typed + TICK_RATE));
    }

    #[test]
    fn the_short_preview_polls_do_not_tick() {
        let start = Instant::now();
        let mut idle = IdleTick::new(start);
        // 4 ms polls that time out while a read is out are not idle ticks.
        for step in 1..62u32 {
            assert!(!idle.due(start + Duration::from_millis(4) * step));
        }
        assert!(idle.due(start + TICK_RATE));
    }
}
