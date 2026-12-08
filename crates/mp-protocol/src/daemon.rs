//! The lifecycle surface's typed members.
//!
//! `daemon.status` is answered before the handshake and its result is read as
//! JSON by `mp daemon status`; the members a client may branch on are typed
//! here, starting with `connections` (PERSO-221).

use serde::{Deserialize, Serialize};

/// One bootstrapped connection's outbound event queue, as `daemon.status`
/// lists it in `connections`.
///
/// The queue is the one buffer between the daemon's fan-out and that
/// connection's socket: a client that reads keeps it empty, and one that stops
/// reading grows it up to its caps, after which the daemon discards the queued
/// domain events, asks the client to bootstrap again and sets `overflowed`
/// until it does. A connection that never bootstrapped receives no events and
/// is not listed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ConnectionQueue {
    /// The connection's id, the `connection` its `state.bootstrap` answered.
    pub connection: u64,
    /// The kind its `initialize` announced: `cli`, `tui` or `gui`.
    pub client: String,
    /// How many events are queued for it and not yet written.
    pub events: u64,
    /// What those events weigh, in bytes of payload.
    pub bytes: u64,
    /// Whether the queue overflowed and the client has been asked to
    /// bootstrap again: until it does, the daemon drops every domain event
    /// for it.
    pub overflowed: bool,
}

/// An account's engine turn held past the daemon's watchdog threshold, as
/// the `stuck_turn` of an account in `daemon.status` and in
/// `diagnostic.health` (PERSO-394); `null` there while the turn is free or
/// held for less.
///
/// Every sync, drain, send and drafts reconcile of an account takes its one
/// turn, so an operation that never lets go of it (a request waiting on a
/// dead connection) stalls the whole account without an error to show.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct StuckTurn {
    /// What holds the turn, in words: `the drafts reconcile`, `the sync body
    /// of a Full tick`, `a send`.
    pub operation: String,
    /// When it took the turn, as RFC 3339.
    pub since: String,
    /// How long it has held it, in whole seconds.
    pub held_secs: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    /// The committed `daemon.status` fixture's `connections` decode and
    /// re-encode to the same JSON.
    #[test]
    fn the_status_fixtures_connections_round_trip() {
        let raw = include_str!("../fixtures/daemon.status.response.json");
        let response: Value = serde_json::from_str(raw).expect("the fixture is JSON");
        let connections = response["result"]["connections"].clone();
        let typed: Vec<ConnectionQueue> =
            serde_json::from_value(connections.clone()).expect("the connections decode");
        assert_eq!(typed.len(), 2);
        assert!(typed[1].overflowed);
        assert_eq!(serde_json::to_value(&typed).unwrap(), connections);
    }

    /// The committed `daemon.status` fixture's accounts carry a `stuck_turn`
    /// each: `null` on a free turn, and a held one decodes and re-encodes to
    /// the same JSON.
    #[test]
    fn the_status_fixtures_stuck_turns_round_trip() {
        let raw = include_str!("../fixtures/daemon.status.response.json");
        let response: Value = serde_json::from_str(raw).expect("the fixture is JSON");
        let turns: Vec<Value> = response["result"]["accounts"]
            .as_array()
            .expect("accounts")
            .iter()
            .map(|account| account["stuck_turn"].clone())
            .collect();
        let typed: Vec<Option<StuckTurn>> =
            serde_json::from_value(Value::from(turns.clone())).expect("the stuck turns decode");
        assert_eq!(typed[0], None);
        assert_eq!(
            typed[1].as_ref().map(|turn| turn.operation.as_str()),
            Some("the drafts reconcile")
        );
        assert_eq!(serde_json::to_value(&typed).unwrap(), Value::from(turns));
    }
}
