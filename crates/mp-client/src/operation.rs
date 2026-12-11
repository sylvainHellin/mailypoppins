//! Connect, subscribe, start an operation, settle it: the sequence a one-shot
//! client opens every durable command with, over one [`Connection`].
//!
//! Lifted from `src/main.rs` (`daemon_connection`, `operation_session`,
//! `run_admin_operation`, `settle`, `await_operation`) so a second consumer
//! does not reinvent it. What stayed in the binary is policy: where the socket
//! is, whether to start a daemon on demand, which budget each method gets, and
//! what a failure prints and exits with.
//!
//! The order matters and is the protocol's: a connection receives
//! `operation.progress` and `operation.finished` only after it subscribed,
//! which `state.bootstrap` is ([`Connection::subscribe_within`]), so a client
//! that started an operation first would wait for a notification nobody
//! addressed to it.
//!
//! A long-lived client with a [`Session`](crate::session::Session) does not
//! use this: its session thread already reads every notification, and it
//! settles an operation from the event stream instead.

use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};

pub use mp_protocol::events::{
    KIND_DAEMON_SHUTTING_DOWN, KIND_OPERATION_FINISHED, KIND_OPERATION_PROGRESS,
};

use crate::types::{ClientError, ClientInfo, Identity, InitializeResult};
use crate::Connection;

/// How one operation ended.
#[derive(Clone, Debug, PartialEq)]
pub enum Settled {
    /// The `result` a succeeded operation produced.
    Done(Value),
    /// The message a failed or cancelled operation stopped with.
    Failed(String),
}

impl Connection {
    /// Connect to `socket` and complete the `initialize` handshake, both under
    /// `budget`.
    ///
    /// [`ClientError::NotRunning`] when nothing listens there, which is the one
    /// failure a caller answers by starting a daemon; [`ClientError::Timeout`]
    /// (method `initialize`) when the handshake did not complete in time.
    pub async fn open(
        socket: &Path,
        info: ClientInfo,
        identity: Identity,
        budget: Duration,
    ) -> Result<(Connection, InitializeResult), ClientError> {
        Connection::open_requiring(socket, info, identity, &[], budget).await
    }

    /// [`Connection::open`] requiring `required` at the handshake, so a daemon
    /// that lacks one refuses the connection with `capability_missing`
    /// ([`ClientError::Rpc`]) instead of a `-32601` at the first call that
    /// needs it.
    pub async fn open_requiring(
        socket: &Path,
        info: ClientInfo,
        identity: Identity,
        required: &[&str],
        budget: Duration,
    ) -> Result<(Connection, InitializeResult), ClientError> {
        Connection::open_with(socket, info, identity, required, &[], budget).await
    }

    /// [`Connection::open_requiring`] also offering `optional`: a daemon that
    /// knows one names it in the capabilities it negotiates, and one that does
    /// not still accepts the connection.
    pub async fn open_with(
        socket: &Path,
        info: ClientInfo,
        identity: Identity,
        required: &[&str],
        optional: &[&str],
        budget: Duration,
    ) -> Result<(Connection, InitializeResult), ClientError> {
        let handshake = async {
            let mut connection = Connection::connect(socket).await?;
            let hello = connection
                .initialize(info, identity, required, optional)
                .await?;
            Ok::<_, ClientError>((connection, hello))
        };
        match tokio::time::timeout(budget, handshake).await {
            Ok(opened) => opened,
            Err(_) => Err(ClientError::Timeout {
                method: "initialize".to_string(),
                after: budget,
            }),
        }
    }

    /// Subscribe this connection to events by bootstrapping it, and answer the
    /// snapshot as the daemon sent it.
    ///
    /// Raw rather than decoded into `mp_protocol::state::Bootstrap`, because a
    /// one-shot command bootstraps to subscribe and reads nothing of the
    /// snapshot; a caller that wants it typed decodes the value.
    pub async fn subscribe_within(&mut self, budget: Duration) -> Result<Value, ClientError> {
        self.call_within("state.bootstrap", json!({}), budget).await
    }

    /// Follow the operation `id` to its end, handing each `operation.progress`
    /// payload to `on_progress` on the way.
    ///
    /// Events rather than polling: a progress report lives on
    /// `operation.progress`, and a poll of `operation.status` only ever sees
    /// the newest one. Both kinds are lifecycle events, so neither is coalesced
    /// away nor dropped when a slow client overflows its queue. There is no
    /// budget: a full sync takes as long as the mailbox does. Notifications
    /// about other operations and other kinds are skipped.
    ///
    /// [`ClientError::Closed`] when the daemon closes the connection first.
    pub async fn await_operation(
        &mut self,
        id: &str,
        mut on_progress: impl FnMut(&Value),
    ) -> Result<Settled, ClientError> {
        self.await_operation_events(id, |kind, payload| {
            if kind == KIND_OPERATION_PROGRESS {
                on_progress(payload);
            }
        })
        .await
    }

    /// [`Connection::await_operation`], handing `on_event` every event the
    /// operation `id` publishes before it finishes, as `(kind, payload)`:
    /// its progress reports and what it streams, such as the hits of a
    /// `message.search_server` (`message.server_hit`).
    ///
    /// `daemon.shutting_down` reaches `on_event` too, though it names no
    /// operation: it is about every operation still running, and a client that
    /// heard it can tell the cancel or the hang-up that follows from one the
    /// user or a crash caused.
    pub async fn await_operation_events(
        &mut self,
        id: &str,
        mut on_event: impl FnMut(&str, &Value),
    ) -> Result<Settled, ClientError> {
        loop {
            let Some(notification) = self.next_notification().await else {
                return Err(ClientError::Closed);
            };
            let params = notification.params;
            if params["kind"] == KIND_DAEMON_SHUTTING_DOWN {
                on_event(KIND_DAEMON_SHUTTING_DOWN, &params["payload"]);
                continue;
            }
            if params["payload"]["operation_id"].as_str() != Some(id) {
                continue;
            }
            match params["kind"].as_str() {
                Some(KIND_OPERATION_FINISHED) => {
                    let payload = &params["payload"];
                    return Ok(match payload["state"].as_str() {
                        Some("succeeded") => Settled::Done(payload["result"].clone()),
                        _ => Settled::Failed(
                            payload["error"]["message"]
                                .as_str()
                                .unwrap_or_default()
                                .to_string(),
                        ),
                    });
                }
                Some(kind) => on_event(kind, &params["payload"]),
                None => {}
            }
        }
    }

    /// Settle the operation a call answered `{operation_id}` for, with no
    /// progress to render.
    pub async fn settle(&mut self, started: &Value) -> Result<Settled, ClientError> {
        let id = started["operation_id"].as_str().unwrap_or_default();
        self.await_operation(id, |_| {}).await
    }

    /// Start one operation-kind method under `budget` and follow it to its
    /// end: the call, then [`Connection::await_operation`].
    ///
    /// The daemon's refusal to start it is [`ClientError::Rpc`], exactly as a
    /// plain call's; a failure after it started is [`Settled::Failed`].
    pub async fn run_operation(
        &mut self,
        method: &str,
        params: Value,
        budget: Duration,
        on_progress: impl FnMut(&Value),
    ) -> Result<Settled, ClientError> {
        let started = self.call_within(method, params, budget).await?;
        let id = started["operation_id"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        self.await_operation(&id, on_progress).await
    }
}

/// JSON-RPC's invalid-params code, which `operation.cancel` answers an
/// operation that is not running with.
const INVALID_PARAMS: i32 = -32602;

/// Whether `error`, the daemon's refusal of an `operation.cancel`, says the
/// operation is not running any more: it already settled, or the daemon has
/// forgotten it.
///
/// Both are `-32602` with the operation's id in `data`
/// (`src/daemon/operations.rs`), which tells them from a malformed request,
/// and either way the cancel has nothing left to stop: a client says it came
/// too late, not that it failed, and the operation's own end says how it went.
pub fn cancel_came_too_late(error: &mp_protocol::RpcError) -> bool {
    error.code == INVALID_PARAMS
        && error
            .data
            .as_ref()
            .is_some_and(|data| data["operation_id"].is_string())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    use super::*;

    /// A cancel refused for an operation that is over, or forgotten, came too
    /// late; any other refusal is the cancel failing.
    #[test]
    fn a_cancel_refused_for_an_operation_that_is_over_came_too_late() {
        let refusal = |code: i32, data: Option<Value>| mp_protocol::RpcError {
            code,
            message: "refused".to_string(),
            data,
        };
        assert!(cancel_came_too_late(&refusal(
            -32602,
            Some(json!({"operation_id": "abc", "state": "succeeded"}))
        )));
        assert!(cancel_came_too_late(&refusal(
            -32602,
            Some(json!({"operation_id": "abc"}))
        )));
        assert!(!cancel_came_too_late(&refusal(-32602, None)));
        assert!(!cancel_came_too_late(&refusal(
            -32003,
            Some(json!({"operation_id": "abc"}))
        )));
    }

    /// A socket in a scratch directory of its own.
    fn socket(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mp-client-op-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch dir");
        let socket = dir.join("d.sock");
        let _ = std::fs::remove_file(&socket);
        socket
    }

    /// A stand-in daemon that answers `state.bootstrap`, then `sync.full` with
    /// an operation id, then publishes two unrelated events, a progress report
    /// and the finish, in that order, and closes.
    async fn scripted(listener: UnixListener) {
        let (stream, _) = listener.accept().await.expect("accept");
        let (read, mut write) = stream.into_split();
        let mut lines = BufReader::new(read).lines();
        let send = |value: Value| {
            let mut line = serde_json::to_vec(&value).expect("json");
            line.push(b'\n');
            line
        };
        for _ in 0..2 {
            let request: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let result = match request["method"].as_str() {
                Some("state.bootstrap") => json!({"revision": 1}),
                _ => json!({"operation_id": "op-1"}),
            };
            let frame = send(json!({"jsonrpc": "2.0", "id": request["id"], "result": result}));
            write.write_all(&frame).await.unwrap();
        }
        let event = |kind: &str, payload: Value| {
            json!({"jsonrpc": "2.0", "method": "state.event",
                   "params": {"instance_id": "i", "revision": 2, "kind": kind, "payload": payload}})
        };
        for value in [
            event(
                "operation.finished",
                json!({"operation_id": "other", "state": "succeeded"}),
            ),
            event("sync.completed", json!({"account": "a"})),
            event(
                "operation.progress",
                json!({"operation_id": "op-1", "done": 1}),
            ),
            event(
                "message.server_hit",
                json!({"operation_id": "op-1", "hit": {"subject": "ledger"}}),
            ),
            event(
                "operation.finished",
                json!({"operation_id": "op-1", "state": "succeeded", "result": {"n": 3}}),
            ),
        ] {
            let frame = send(value);
            write.write_all(&frame).await.unwrap();
        }
    }

    #[tokio::test]
    async fn subscribe_start_and_settle_follow_only_their_own_operation() {
        let path = socket("settle");
        let daemon = tokio::spawn(scripted(UnixListener::bind(&path).expect("bind")));
        let mut conn = Connection::connect(&path).await.expect("connect");

        let snapshot = conn
            .subscribe_within(Duration::from_secs(5))
            .await
            .expect("bootstrap");
        assert_eq!(snapshot["revision"], json!(1));

        let mut progress = Vec::new();
        let settled = conn
            .run_operation("sync.full", json!({}), Duration::from_secs(5), |p| {
                progress.push(p["done"].clone())
            })
            .await
            .expect("settled");
        assert_eq!(settled, Settled::Done(json!({"n": 3})));
        assert_eq!(
            progress,
            vec![json!(1)],
            "another operation's events are skipped"
        );
        daemon.await.expect("the script ran");
    }

    /// What an operation streams reaches the caller beside its progress, and
    /// another operation's and a stateless event's do not.
    #[tokio::test]
    async fn every_event_of_the_operation_reaches_the_event_handler() {
        let path = socket("events");
        let daemon = tokio::spawn(scripted(UnixListener::bind(&path).expect("bind")));
        let mut conn = Connection::connect(&path).await.expect("connect");
        conn.subscribe_within(Duration::from_secs(5))
            .await
            .expect("bootstrap");
        let started = conn
            .call_within("message.search_server", json!({}), Duration::from_secs(5))
            .await
            .expect("started");
        assert_eq!(started["operation_id"], json!("op-1"));

        let mut seen = Vec::new();
        let settled = conn
            .await_operation_events("op-1", |kind, payload| {
                seen.push((kind.to_string(), payload.clone()))
            })
            .await
            .expect("settled");
        assert_eq!(settled, Settled::Done(json!({"n": 3})));
        let kinds: Vec<&str> = seen.iter().map(|(kind, _)| kind.as_str()).collect();
        assert_eq!(kinds, ["operation.progress", "message.server_hit"]);
        assert_eq!(seen[1].1["hit"]["subject"], json!("ledger"));
        daemon.await.expect("the script ran");
    }

    #[tokio::test]
    async fn a_daemon_that_closes_mid_operation_is_a_closed_error() {
        let path = socket("closed");
        let listener = UnixListener::bind(&path).expect("bind");
        let daemon = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.expect("accept");
            drop(stream);
        });
        let mut conn = Connection::connect(&path).await.expect("connect");
        daemon.await.expect("closed");
        let error = conn
            .await_operation("op-1", |_| {})
            .await
            .expect_err("nothing will finish");
        assert!(matches!(error, ClientError::Closed), "got {error:?}");
    }

    #[tokio::test]
    async fn opening_nothing_is_not_running() {
        let path = socket("absent");
        let error = Connection::open(
            &path,
            ClientInfo {
                kind: crate::ClientKind::Gui,
                app_version: "0".to_string(),
            },
            Identity {
                data_dir: "/d".into(),
                config_dir: "/c".into(),
            },
            Duration::from_secs(1),
        )
        .await
        .expect_err("nothing listens");
        assert!(matches!(error, ClientError::NotRunning), "got {error:?}");
    }
}
