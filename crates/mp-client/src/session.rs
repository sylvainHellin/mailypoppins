//! A client's daemon session (P5-U2, #0124): one connection, one thread, and a
//! blocking door onto it.
//!
//! Written for the TUI and lifted here from `clients/tui` unchanged, so every
//! client (the TUI, the desktop GUI) shares one session kernel; `mp_tui`
//! re-exports it as `mp_tui::session`. What follows still reads from the TUI's
//! side, because the TUI is the client whose constraints shaped it.
//!
//! The TUI's main loop is synchronous and `mp`'s `main` is already inside a
//! `#[tokio::main]` runtime, so neither can drive an async call: blocking on
//! the current runtime from inside it panics, and turning `run_loop` async
//! would put a frame-painting loop on a worker thread. A [`Session`] therefore
//! owns a thread of its own with a current-thread runtime on it, and the UI
//! thread talks to it over channels. That thread does the connecting too:
//! [`Connection`] holds a `tokio::net::UnixStream` registered with
//! the runtime that created it, so a connection opened in `main` and moved here
//! would be bound to a driver that is not running.
//!
//! # What routes through it
//!
//! `mailypoppins::daemon::client::client_session`, the same door every migrated
//! CLI command goes through, so the TUI inherits its behaviour whole: the
//! socket path, the on-demand start with its one budget,
//! `MAILYPOPPINS_DAEMON_AUTOSTART`, the exit-4 diagnostic, and the
//! `MAILYPOPPINS_DAEMON_REQUIRE` flag that a run really did reach a daemon. A
//! second connect routine here would be a second set of those decisions.
//!
//! It is **injected** rather than called (#0126, P5-U10f). All three of the
//! things that door needs are the binary's: the data directory the socket path
//! is derived from, the routine that spawns `mp daemon run`, and the
//! process-global flag the parity gate reads. This crate links neither the
//! daemon nor the lifecycle that owns them, so a [`Connector`] of two function
//! pointers is what crosses the boundary; the binary builds it, `mp_tui::run`
//! passes it straight through, and nothing else about the connect changed: the
//! same routine runs, on the same thread, with the same budget.
//!
//! # The events, and the daemon going away
//!
//! The connection is a subscriber from its first `state.bootstrap` on, and the
//! thread reads that stream between calls (P5-U8): every notification is
//! decoded into an [`Incoming`] and posted to the UI thread, which drains it
//! before the next paint. [`Connection`] buffers a notification it
//! meets while reading a reply, so nothing is mistaken for an answer and
//! nothing is dropped; what used to make that buffer unbounded was that nobody
//! read it, and somebody does now.
//!
//! A daemon that goes away is read off the same stream: the notification
//! reader answering `None` is the socket closing, which is posted as
//! [`Incoming::Disconnected`] and followed by reconnect attempts on a widening
//! gap. A call made while there is no daemon is refused at once rather than
//! waiting out the 30 s ceiling, and **nothing falls back to the store**: a
//! client that answered a dead daemon by opening the store itself would be the
//! second engine the whole architecture exists to prevent.
//!
//! The reconnect goes through the connector's second half,
//! `mailypoppins::daemon::client::reopen_session`, which is `client_session`
//! with the exit-4 diagnostic replaced by a `None`: the
//! auto-start policy and the `MAILYPOPPINS_DAEMON_REQUIRE` bookkeeping are the
//! same ones, because a reconnect is a connect, but a TUI on the alternate
//! screen may not be ended by a diagnostic printed into a terminal in raw mode.
//!
//! # Lifetime
//!
//! The `App` owns the `Session`, so quitting drops it, which drops the call
//! channel, which ends the loop on the session thread, which drops the
//! connection and closes the socket. [`Session::close`] is the same teardown
//! done early and waited for, which is what `run_loop` calls on its way out so
//! the daemon sees the client leave before the process does.

use std::future::Future;
use std::pin::Pin;
use std::sync::mpsc as sync_mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use anyhow::{anyhow, Result};
use log::{debug, info, warn};
use serde_json::{json, Value};
use tokio::sync::mpsc as async_mpsc;

use crate::types::ClientError;
use crate::{Connection, Inbound};
use mp_protocol::listing::{
    ConversationListing, ConversationRow, ConversationRowsChunk, MessageListRow,
    MessageListStreamStarted, MessageListing, MessageRowsChunk, METHOD_MESSAGE_LIST_CONVERSATIONS,
    METHOD_MESSAGE_LIST_STREAM,
};
use mp_protocol::state::Bootstrap;
use mp_protocol::{
    EventEnvelope, RpcError, METHOD_MESSAGE_CONVERSATIONS, METHOD_MESSAGE_ROWS, METHOD_STATE_EVENT,
    METHOD_STATE_RESYNC_REQUIRED,
};

use crate::events::{Incoming, Subscription};

/// How long [`Session::connect`] waits for the connect-and-handshake sequence
/// before giving up on the session thread.
///
/// A ceiling over the connector's own budget (5 s of auto-start by default,
/// plus one 10 s handshake timeout) rather than a competing deadline: reaching
/// it means the session thread is wedged, not that a daemon was slow, and the
/// TUI starts without a session instead of never starting at all.
const CONNECT_CEILING: Duration = Duration::from_secs(30);

/// How long a blocking [`Session::call`] waits for its answer; a caller with
/// another budget uses [`Session::call_within`].
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// First gap between reconnect attempts after the daemon went away.
///
/// Short, because the common case is a daemon that was restarted deliberately
/// and is back within a second; the gap widens to [`RECONNECT_MAX`] so a
/// machine with no daemon coming back does not spend the session connecting.
const RECONNECT_MIN: Duration = Duration::from_millis(250);

/// The longest gap between two reconnect attempts.
const RECONNECT_MAX: Duration = Duration::from_secs(2);

/// How much longer than its budget the caller of a streamed listing waits on
/// its channel, so the answer it sees is the session thread's (a listing, or
/// the timeout that thread answered after cancelling the stream) and not its
/// own `recv_timeout`.
const STREAM_ANSWER_GRACE: Duration = Duration::from_secs(2);

/// How long the session thread keeps reading for a stream's
/// `operation.finished` once it has given up on the stream.
///
/// The finish normally follows the `operation.cancel` within a frame or two;
/// this bounds the one case where it never comes, a connection that never
/// bootstrapped and therefore receives no operation event at all.
const STREAM_SETTLE_GRACE: Duration = Duration::from_secs(5);

/// One piece of work handed to the session thread, with what to do with the
/// answer.
///
/// The continuation is a closure rather than a reply channel so one call site
/// can block on the answer and another can post it to the UI's background
/// channel, without a second variant for each.
enum Call {
    /// One method, answered with its `result`.
    Plain {
        method: String,
        params: Value,
        then: Box<dyn FnOnce(Result<Value, Failure>) + Send>,
    },
    /// One `message.list_stream` or `message.list_conversations`, collected
    /// into a listing (#0138, #0142); which one is the kind of `then`.
    ///
    /// The deadline travels with the call because the session thread is the
    /// only place that can act on it: at the deadline it cancels the stream,
    /// answers the caller with a timeout, and keeps discarding the stream's
    /// rows until its finish arrives.
    Stream {
        account: String,
        mailbox: String,
        deadline: std::time::Instant,
        budget: Duration,
        then: StreamReply,
    },
}

/// What a streamed listing's caller is answered through.
type Reply<L> = Box<dyn FnOnce(Result<L, Failure>) + Send>;

/// The caller of one stream, by the kind of listing it waits for.
enum StreamReply {
    /// A `message.list_stream`.
    Messages(Reply<MessageListing>),
    /// A `message.list_conversations`.
    Conversations(Reply<ConversationListing>),
}

impl Call {
    /// Answer the call with `failure`, whichever kind it is.
    fn fail(self, failure: Failure) {
        match self {
            Call::Plain { then, .. } => then(Err(failure)),
            Call::Stream {
                then: StreamReply::Messages(then),
                ..
            } => then(Err(failure)),
            Call::Stream {
                then: StreamReply::Conversations(then),
                ..
            } => then(Err(failure)),
        }
    }
}

/// One kind of streamed listing, as the session thread collects it: the flat
/// `message.list_stream` or the grouped `message.list_conversations` (#0142).
///
/// The collector, the deadline, the cancel, the contiguity checks and the drop
/// of a stray chunk are written once over this, so the second stream inherits
/// every rule of the first rather than a copy of them.
trait StreamChunk: serde::de::DeserializeOwned + Sized + Send + 'static {
    /// One row of the stream.
    type Row: Send + 'static;
    /// What the collected rows make up.
    type Listing: Send + 'static;
    /// The method that starts the stream.
    const METHOD: &'static str;
    /// The notification method its chunks travel under.
    const NOTIFICATION: &'static str;

    fn operation_id(&self) -> &str;
    fn offset(&self) -> u64;
    fn into_rows(self) -> Vec<Self::Row>;
    /// The chunk an inbound frame is when the connection decoded it typed as
    /// one of this kind, or the frame back.
    fn from_inbound(inbound: Inbound) -> Result<Self, Inbound>;
    /// The listing the stream's head and its rows make up.
    fn listing(started: MessageListStreamStarted, rows: Vec<Self::Row>) -> Self::Listing;
    /// The caller's reply, as the call carries it.
    fn reply(then: Reply<Self::Listing>) -> StreamReply;
}

impl StreamChunk for MessageRowsChunk {
    type Row = MessageListRow;
    type Listing = MessageListing;
    const METHOD: &'static str = METHOD_MESSAGE_LIST_STREAM;
    const NOTIFICATION: &'static str = METHOD_MESSAGE_ROWS;

    fn operation_id(&self) -> &str {
        &self.operation_id
    }

    fn offset(&self) -> u64 {
        self.offset
    }

    fn into_rows(self) -> Vec<MessageListRow> {
        self.rows
    }

    fn from_inbound(inbound: Inbound) -> Result<Self, Inbound> {
        match inbound {
            Inbound::Rows(chunk) => Ok(chunk),
            other => Err(other),
        }
    }

    fn listing(started: MessageListStreamStarted, rows: Vec<MessageListRow>) -> MessageListing {
        MessageListing {
            account: started.account,
            mailbox: started.mailbox,
            total: started.total,
            messages: rows,
        }
    }

    fn reply(then: Reply<MessageListing>) -> StreamReply {
        StreamReply::Messages(then)
    }
}

impl StreamChunk for ConversationRowsChunk {
    type Row = ConversationRow;
    type Listing = ConversationListing;
    const METHOD: &'static str = METHOD_MESSAGE_LIST_CONVERSATIONS;
    const NOTIFICATION: &'static str = METHOD_MESSAGE_CONVERSATIONS;

    fn operation_id(&self) -> &str {
        &self.operation_id
    }

    fn offset(&self) -> u64 {
        self.offset
    }

    fn into_rows(self) -> Vec<ConversationRow> {
        self.rows
    }

    fn from_inbound(inbound: Inbound) -> Result<Self, Inbound> {
        match inbound {
            Inbound::Conversations(chunk) => Ok(chunk),
            other => Err(other),
        }
    }

    fn listing(
        started: MessageListStreamStarted,
        rows: Vec<ConversationRow>,
    ) -> ConversationListing {
        ConversationListing {
            account: started.account,
            mailbox: started.mailbox,
            total: started.total,
            conversations: rows,
        }
    }

    fn reply(then: Reply<ConversationListing>) -> StreamReply {
        StreamReply::Conversations(then)
    }
}

/// Why a call on the session thread failed: the daemon's refusal, kept typed
/// so its `data` reaches the caller, an answer that breaks the protocol, or
/// anything else, as its sentence.
enum Failure {
    Refused(RpcError),
    /// The daemon answered something the protocol rules out, such as a stream
    /// with a gap, an overrun or a short total (PERSO-106). Its text is
    /// [`ClientError::Protocol`]'s, `the daemon broke the protocol: <what>`,
    /// which is how a client that classifies a failure by its text (the
    /// desktop's `GuiError::from_call_text`) tells it from an internal fault.
    Protocol(String),
    Other(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Refused(error) => ClientError::Rpc(error.clone()).fmt(f),
            Failure::Protocol(text) => ClientError::Protocol(text.clone()).fmt(f),
            Failure::Other(text) => f.write_str(text),
        }
    }
}

/// A daemon refusal a blocking call answered, `data` included (#0131).
///
/// The `anyhow::Error` [`Session::call_within`] and [`QueryHandle::call_within`]
/// answer wraps one of these when the daemon refused the call, and its text is
/// the text those calls always answered, `<method>: the daemon refused the
/// call: <message> (<code>)`; [`refusal`] reads it back. A client whose
/// refusal carries a payload, such as `draft_invalid`'s `draft.invalid`
/// diagnostics, decodes the payload instead of rebuilding it.
#[derive(Debug, thiserror::Error)]
#[error("{method}: {}", ClientError::Rpc(.error.clone()))]
pub struct Refused {
    /// The method that was refused.
    pub method: String,
    /// The daemon's error, code, message and `data` as they arrived.
    pub error: RpcError,
}

/// The daemon's refusal behind an error a blocking call answered, or `None`
/// for a failure of any other kind (a timeout, a closed session).
pub fn refusal(error: &anyhow::Error) -> Option<&RpcError> {
    error
        .downcast_ref::<Refused>()
        .map(|refused| &refused.error)
}

/// Whether `message` is a daemon's refusal of `param` because its `method` does
/// not know it: a daemon from before the parameter existed, which started
/// nothing, so the caller may ask again without it.
pub fn lacks_param(message: &str, method: &str, param: &str) -> bool {
    message.contains(&format!("{method} has no {param} parameter"))
}

/// How the binary opens the first connection, and how it opens a replacement.
///
/// Two function pointers rather than a trait: both are plain `async fn`s of
/// `mailypoppins::daemon::client` and neither carries state, so a pointer is
/// the whole of what has to cross the crate boundary, and `Copy + Send` is what
/// lets the session thread keep one for the reconnect loop.
///
/// The halves differ in exactly one way, and it is the reason there are two.
/// `open` may end the process with the exit-4 diagnostic, which is right for a
/// first connect that has not entered the alternate screen yet; `reopen`
/// answers `None` instead, because a TUI in raw mode may not be ended by a
/// sentence printed into it.
#[derive(Clone, Copy)]
pub struct Connector {
    /// Connect, starting a daemon on demand, or end the process.
    pub open: OpenSession,
    /// Connect again, or answer `None` and let the caller back off.
    pub reopen: ReopenSession,
}

/// The first connect: a connection, or a process that has already exited.
pub type OpenSession = fn() -> Pin<Box<dyn Future<Output = Connection> + Send>>;

/// A reconnect: a connection and the instance id behind it, or nothing yet.
pub type ReopenSession = fn() -> Pin<Box<dyn Future<Output = Option<(Connection, String)>> + Send>>;

/// A live daemon session: the thread, and the door onto it.
pub struct Session {
    /// `None` once [`Session::close`] has run, which is what makes closing
    /// twice (explicitly, then in `Drop`) harmless.
    calls: Option<async_mpsc::UnboundedSender<Call>>,
    /// The UI thread's end of the event stream, handed out once by
    /// [`Session::events`] and `None` afterwards: one drain, one reader.
    events: Option<Subscription>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("open", &self.calls.is_some())
            .finish()
    }
}

impl Session {
    /// Connect to the daemon, starting one on demand, and hand back the
    /// session.
    ///
    /// Blocks until the handshake is done, because everything after it is
    /// cheaper with a connection than without one, and because a failure has to
    /// reach the user before the alternate screen is entered: `client_session`
    /// prints the exit-4 diagnostic and ends the process, and a terminal in raw
    /// mode would swallow it.
    ///
    /// `Err` is a wedged session thread and nothing else; every ordinary
    /// failure to reach a daemon has already exited by then.
    pub fn connect(connector: Connector) -> Result<Session> {
        Session::start(connector.open, connector.reopen)
    }

    /// [`Session::connect`] with the first connect as any closure, which is
    /// what lets a test point a session at a socket of its own without a
    /// static: [`Connector`]'s halves are plain function pointers.
    fn start<O>(open: O, reopen: ReopenSession) -> Result<Session>
    where
        O: FnOnce() -> Pin<Box<dyn Future<Output = Connection> + Send>> + Send + 'static,
    {
        let (calls, inbox) = async_mpsc::unbounded_channel::<Call>();
        let (ready, connected) = sync_mpsc::sync_channel::<()>(1);
        let (events, subscription) = sync_mpsc::channel::<Incoming>();

        let thread = std::thread::Builder::new()
            .name("mp-tui-session".to_string())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(e) => {
                        warn!("[tui] the daemon session could not start a runtime: {e}");
                        return;
                    }
                };
                runtime.block_on(async move {
                    // Exits the process with the exit-4 diagnostic when no
                    // daemon can be reached, which is the contract every
                    // migrated command already runs under. Only the *first*
                    // connect does: a reconnect answers instead of ending a run
                    // that is already on the alternate screen.
                    let connection = open().await;
                    info!("[tui] daemon session open");
                    // A closed receiver means `connect` gave up waiting; the
                    // loop below still runs, and the first dropped sender ends
                    // it.
                    let _ = ready.try_send(());
                    serve(connection, inbox, events, reopen).await;
                    info!("[tui] daemon session closed");
                });
            })?;

        match connected.recv_timeout(CONNECT_CEILING) {
            Ok(()) => Ok(Session {
                calls: Some(calls),
                events: Some(subscription),
                thread: Some(thread),
            }),
            Err(e) => Err(anyhow!(
                "the daemon session did not come up within {}s: {e}",
                CONNECT_CEILING.as_secs()
            )),
        }
    }

    /// A session served by something in this process rather than by a daemon
    /// over a socket.
    ///
    /// The shape is the real one exactly: a thread of its own owns the
    /// answering end, and the UI thread reaches it over the same call channel,
    /// so a test drives the whole door (`Session::handle`, `QueryHandle::call`,
    /// the 30 s ceiling) and not a shortcut around it.
    ///
    /// `build` runs **on the session thread** and hands back what answers
    /// there, because the fixture has thread-local state to install first (the
    /// data-root override of #0077) and because whatever it builds must not
    /// have to be `Send` after that point.
    #[cfg(any(test, feature = "test-support"))]
    pub fn serving<Q, B>(build: B) -> Session
    where
        Q: crate::queries::Queries,
        B: FnOnce() -> Q + Send + 'static,
    {
        let (calls, mut inbox) = async_mpsc::unbounded_channel::<Call>();
        let thread = std::thread::Builder::new()
            .name("mp-tui-session-test".to_string())
            .spawn(move || {
                let queries = build();
                let failure = |e: anyhow::Error| match e.downcast::<Refused>() {
                    Ok(refused) => Failure::Refused(refused.error),
                    Err(e) => Failure::Other(format!("{e:#}")),
                };
                while let Some(call) = inbox.blocking_recv() {
                    match call {
                        Call::Plain {
                            method,
                            params,
                            then,
                        } => then(queries.call(&method, params).map_err(failure)),
                        Call::Stream {
                            account,
                            mailbox,
                            then: StreamReply::Messages(then),
                            ..
                        } => then(queries.list_stream(&account, &mailbox).map_err(failure)),
                        Call::Stream {
                            account,
                            mailbox,
                            then: StreamReply::Conversations(then),
                            ..
                        } => then(
                            queries
                                .list_conversations(&account, &mailbox)
                                .map_err(failure),
                        ),
                    }
                }
            })
            .expect("a test session thread");
        Session {
            calls: Some(calls),
            // Nothing publishes to a fixture, so a test that asked for the
            // stream would drain an empty one for ever; the rows that exercise
            // the drain feed it a `Sender` of their own.
            events: None,
            thread: Some(thread),
        }
    }

    /// The event stream, once.
    ///
    /// `None` on the second call and for a session that serves no daemon: the
    /// drain is the loop's and there is exactly one of it.
    pub fn events(&mut self) -> Option<Subscription> {
        self.events.take()
    }

    /// Post a call and hand its answer to `then`, on the session thread.
    ///
    /// Never blocks: this is what a paint-driven loop uses so that waiting for
    /// the daemon never costs a frame. `then` runs off the UI thread, so it
    /// posts to a channel rather than touching the `App`.
    pub fn dispatch<F>(&self, method: &str, params: Value, then: F)
    where
        F: FnOnce(Result<Value, String>) + Send + 'static,
    {
        let call = Call::Plain {
            method: method.to_string(),
            params,
            then: Box::new(move |answer| then(answer.map_err(|e| e.to_string()))),
        };
        let closed = || Failure::Other("the daemon session is closed".to_string());
        let Some(sender) = self.calls.as_ref() else {
            call.fail(closed());
            return;
        };
        if let Err(e) = sender.send(call) {
            e.0.fail(closed());
        }
    }

    /// Call one method and wait for its answer.
    ///
    /// The door the query layer (P5-U4) uses for a read the frame cannot be
    /// painted without. It blocks the UI thread, so a call that can be awaited
    /// off-frame belongs in [`Session::dispatch`] or on a [`QueryHandle`] of a
    /// worker thread instead.
    pub fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.call_within(method, params, DEFAULT_CALL_TIMEOUT)
    }

    /// [`Session::call`] under a budget of the caller's choosing.
    ///
    /// The budget bounds how long this thread waits, not the call: a call that
    /// outlives it still runs to its end on the session thread, and its answer
    /// is dropped.
    pub fn call_within(&self, method: &str, params: Value, budget: Duration) -> Result<Value> {
        match self.calls.as_ref() {
            Some(calls) => call_on(calls, method, params, budget),
            None => Err(anyhow!("{method}: the daemon session is closed")),
        }
    }

    /// One whole mailbox through `message.list_stream`, collected into the
    /// listing a `message.list` answer decodes into (#0138), within
    /// [`DEFAULT_CALL_TIMEOUT`].
    pub fn list_stream(&self, account: &str, mailbox: &str) -> Result<MessageListing> {
        self.list_stream_within(account, mailbox, DEFAULT_CALL_TIMEOUT)
    }

    /// [`Session::list_stream`] under a budget of the caller's choosing.
    ///
    /// Unlike [`Session::call_within`]'s, the budget bounds the stream itself:
    /// the session thread cancels a stream still running at the deadline,
    /// answers this call with a timeout, and serves the next call once the
    /// stream's finish has arrived.
    pub fn list_stream_within(
        &self,
        account: &str,
        mailbox: &str,
        budget: Duration,
    ) -> Result<MessageListing> {
        match self.calls.as_ref() {
            Some(calls) => stream_on::<MessageRowsChunk>(calls, account, mailbox, budget),
            None => Err(anyhow!(
                "{METHOD_MESSAGE_LIST_STREAM}: the daemon session is closed"
            )),
        }
    }

    /// One mailbox as conversations through `message.list_conversations`,
    /// collected as [`Session::list_stream`] collects the flat stream (#0142),
    /// within [`DEFAULT_CALL_TIMEOUT`].
    pub fn list_conversations(&self, account: &str, mailbox: &str) -> Result<ConversationListing> {
        self.list_conversations_within(account, mailbox, DEFAULT_CALL_TIMEOUT)
    }

    /// [`Session::list_conversations`] under a budget of the caller's
    /// choosing, with [`Session::list_stream_within`]'s meaning.
    pub fn list_conversations_within(
        &self,
        account: &str,
        mailbox: &str,
        budget: Duration,
    ) -> Result<ConversationListing> {
        match self.calls.as_ref() {
            Some(calls) => stream_on::<ConversationRowsChunk>(calls, account, mailbox, budget),
            None => Err(anyhow!(
                "{METHOD_MESSAGE_LIST_CONVERSATIONS}: the daemon session is closed"
            )),
        }
    }

    /// A blocking door onto this session that a worker thread can own.
    ///
    /// The `App` owns the `Session` and the UI thread owns the `App`, so a
    /// background load cannot borrow one. A handle is the call channel and
    /// nothing else: it starts no second connection, it keeps no session alive
    /// (a call on a handle whose session has closed fails like any other), and
    /// it is what keeps the mailbox walk of #0003 off the draw thread now that
    /// the walk is a daemon call.
    ///
    /// **A weak sender**, and that is load-bearing (P5-U6): [`Session::close`]
    /// drops the strong one and then *joins* the session thread, whose loop
    /// ends when the last sender goes. A worker holding a strong clone would
    /// therefore keep the thread alive and make quitting block on it, which the
    /// two worker threads that are left can do for as long as their call takes:
    /// the background mailbox load and the startup per-account count. Since
    /// P5-U8 an operation is awaited on the event stream rather than polled, so
    /// no worker outlives a call any more. Weak, the channel closes on quit, the
    /// worker's next call fails with the closed-session error every other
    /// refusal uses, and it ends.
    pub fn handle(&self) -> QueryHandle {
        QueryHandle {
            calls: self
                .calls
                .as_ref()
                .map(async_mpsc::UnboundedSender::downgrade),
        }
    }

    /// Ask for the whole state and hand the decoded snapshot to `then`.
    ///
    /// Off the first-paint path deliberately (#0003, and the plan's "the shell
    /// still paints before any store opens"): the TUI posts this after its
    /// first frame is drawn and applies the answer whenever it lands.
    pub fn dispatch_bootstrap<F>(&self, then: F)
    where
        F: FnOnce(Result<Bootstrap, String>) + Send + 'static,
    {
        self.dispatch("state.bootstrap", serde_json::json!({}), move |result| {
            then(result.and_then(|value| {
                serde_json::from_value::<Bootstrap>(value)
                    .map_err(|e| format!("the bootstrap did not decode: {e}"))
            }))
        });
    }

    /// Close the session and wait for the thread to finish.
    ///
    /// Idempotent: the second call has no sender to drop and no thread to
    /// join, which is what lets `run_loop` close explicitly and `Drop` close
    /// again.
    pub fn close(&mut self) {
        self.calls = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

/// A cloneable, sendable door onto a [`Session`], for a thread that is not the
/// UI thread. See [`Session::handle`].
#[derive(Clone, Debug)]
pub struct QueryHandle {
    /// `None` for a handle taken from a session that was already closed;
    /// weak, so holding one cannot keep the session thread alive past a quit.
    calls: Option<async_mpsc::WeakUnboundedSender<Call>>,
}

impl QueryHandle {
    /// A handle onto no session at all, which answers every call with the same
    /// error a handle taken from a closed session answers with.
    ///
    /// What a client with no `Session` holds: `Session::connect` only fails
    /// when the session thread wedged (every ordinary failure to reach a daemon
    /// has already exited the process), and the run's own
    /// `MAILYPOPPINS_DAEMON_REQUIRE` check fails on the way out. Nothing falls
    /// back to the store behind it.
    pub fn closed() -> QueryHandle {
        QueryHandle { calls: None }
    }

    /// Call one method and wait for its answer, on whatever thread holds this.
    ///
    /// A session that has closed since this handle was taken is the same
    /// refusal as no session at all, which is what lets a worker's poll loop
    /// end on a quit rather than outlive the process's terminal.
    pub fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.call_within(method, params, DEFAULT_CALL_TIMEOUT)
    }

    /// [`QueryHandle::call`] under a budget of the caller's choosing, with
    /// [`Session::call_within`]'s meaning.
    pub fn call_within(&self, method: &str, params: Value, budget: Duration) -> Result<Value> {
        match self.calls.as_ref().and_then(|calls| calls.upgrade()) {
            Some(calls) => call_on(&calls, method, params, budget),
            None => Err(anyhow!("{method}: the daemon session is closed")),
        }
    }

    /// [`Session::list_stream`], on whatever thread holds this.
    pub fn list_stream(&self, account: &str, mailbox: &str) -> Result<MessageListing> {
        self.list_stream_within(account, mailbox, DEFAULT_CALL_TIMEOUT)
    }

    /// [`Session::list_stream_within`], on whatever thread holds this: the
    /// budget is the stream's deadline on the session thread.
    pub fn list_stream_within(
        &self,
        account: &str,
        mailbox: &str,
        budget: Duration,
    ) -> Result<MessageListing> {
        match self.calls.as_ref().and_then(|calls| calls.upgrade()) {
            Some(calls) => stream_on::<MessageRowsChunk>(&calls, account, mailbox, budget),
            None => Err(anyhow!(
                "{METHOD_MESSAGE_LIST_STREAM}: the daemon session is closed"
            )),
        }
    }

    /// [`Session::list_conversations`], on whatever thread holds this.
    pub fn list_conversations(&self, account: &str, mailbox: &str) -> Result<ConversationListing> {
        self.list_conversations_within(account, mailbox, DEFAULT_CALL_TIMEOUT)
    }

    /// [`Session::list_conversations_within`], on whatever thread holds this.
    pub fn list_conversations_within(
        &self,
        account: &str,
        mailbox: &str,
        budget: Duration,
    ) -> Result<ConversationListing> {
        match self.calls.as_ref().and_then(|calls| calls.upgrade()) {
            Some(calls) => stream_on::<ConversationRowsChunk>(&calls, account, mailbox, budget),
            None => Err(anyhow!(
                "{METHOD_MESSAGE_LIST_CONVERSATIONS}: the daemon session is closed"
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// The session thread
// ---------------------------------------------------------------------------

/// Answer calls and publish events until the last door is dropped (P5-U8).
///
/// One `select!` over the two things that can happen: the UI thread asks
/// something, or the daemon says something. They share the connection, so they
/// cannot both hold it, and a loop that read notifications only between calls
/// would sit on an event until the next keystroke.
///
/// Both futures are cancellation-safe, which is what makes the `select!` sound:
/// `recv` on a tokio channel is, and `next_notification` awaits nothing but one
/// `read` and decodes what that read returned before it awaits again.
async fn serve(
    mut connection: Connection,
    mut inbox: async_mpsc::UnboundedReceiver<Call>,
    events: sync_mpsc::Sender<Incoming>,
    reopen: ReopenSession,
) {
    loop {
        // Connected: serve calls, publish notifications.
        let lost = loop {
            tokio::select! {
                call = inbox.recv() => match call {
                    None => return,
                    Some(Call::Plain { method, params, then }) => {
                        let answer = connection
                            .call(&method, params)
                            .await
                            .map_err(|e| match e {
                                ClientError::Rpc(error) => Failure::Refused(error),
                                other => Failure::Other(format!("{other}")),
                            });
                        if let Err(ref e) = answer {
                            warn!("[tui] {method} failed: {e}");
                        }
                        then(answer);
                    }
                    Some(Call::Stream { account, mailbox, deadline, budget, then }) => {
                        let deadline = tokio::time::Instant::from_std(deadline);
                        let lost = match then {
                            StreamReply::Messages(then) => {
                                StreamCall::<MessageRowsChunk>::new(
                                    account, mailbox, deadline, budget, then,
                                )
                                .serve(&mut connection, &events)
                                .await
                            }
                            StreamReply::Conversations(then) => {
                                StreamCall::<ConversationRowsChunk>::new(
                                    account, mailbox, deadline, budget, then,
                                )
                                .serve(&mut connection, &events)
                                .await
                            }
                        };
                        if let Some(lost) = lost {
                            break lost;
                        }
                    }
                },
                inbound = connection.next_inbound() => match inbound {
                    Some(Inbound::Notification(notification)) => publish(&events, notification),
                    Some(Inbound::Rows(_) | Inbound::Conversations(_)) => drop_rows(),
                    None => break "the daemon closed the connection".to_string(),
                },
            }
        };

        // Disconnected: say so, refuse what is asked, and try again.
        warn!("[tui] the daemon session was lost: {lost}");
        if events
            .send(Incoming::Disconnected { reason: lost })
            .is_err()
        {
            return;
        }
        let mut gap = RECONNECT_MIN;
        // A deadline and not a fresh `sleep` per iteration: the UI thread polls
        // this session while it waits, and a timer recreated on every refused
        // call would be reset before it ever fired.
        let mut next_attempt = tokio::time::Instant::now() + gap;
        connection = loop {
            tokio::select! {
                call = inbox.recv() => {
                    let Some(call) = call else { return };
                    // At once rather than after the 30 s ceiling, and from
                    // nowhere else: a client that answered a dead daemon out of
                    // the store would be a second engine.
                    call.fail(Failure::Other("the daemon is not reachable".to_string()));
                }
                _ = tokio::time::sleep_until(next_attempt) => {
                    if let Some((connection, instance_id)) = reopen().await {
                        info!("[tui] reconnected to daemon instance {instance_id}");
                        if events.send(Incoming::Reconnected { instance_id }).is_err() {
                            return;
                        }
                        break connection;
                    }
                    gap = (gap * 2).min(RECONNECT_MAX);
                    next_attempt = tokio::time::Instant::now() + gap;
                }
            }
        };
    }
}

/// One server-initiated notification as the UI thread's [`Incoming`].
///
/// A notification of a method this client does not read is dropped here rather
/// than posted: the drain's bound is a budget for the paint, and spending it on
/// frames nothing reacts to would make a chatty daemon cost the screen.
fn publish(events: &sync_mpsc::Sender<Incoming>, notification: mp_protocol::Notification) {
    let incoming = match notification.method.as_str() {
        METHOD_STATE_EVENT => match serde_json::from_value::<EventEnvelope>(notification.params) {
            Ok(envelope) => Incoming::Event(envelope),
            Err(e) => return warn!("[tui] a state.event did not decode: {e}"),
        },
        METHOD_STATE_RESYNC_REQUIRED => Incoming::Resync {
            instance_id: notification.params["instance_id"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            reason: notification.params["reason"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        },
        METHOD_MESSAGE_ROWS | METHOD_MESSAGE_CONVERSATIONS => return drop_rows(),
        other => return info!("[tui] ignoring the {other} notification"),
    };
    let _ = events.send(incoming);
}

/// A chunk of a stream the session thread is no longer collecting: one it
/// gave up on and whose finish never came, or (which a contiguous stream
/// cannot produce) one past a stream already answered whole. Dropped quietly,
/// since a stream is dozens of them.
fn drop_rows() {
    debug!("[tui] dropping a streamed chunk nobody awaits");
}

/// Post one call and block for its answer, which is what both doors do.
fn call_on(
    calls: &async_mpsc::UnboundedSender<Call>,
    method: &str,
    params: Value,
    budget: Duration,
) -> Result<Value> {
    let (answer, wait) = sync_mpsc::sync_channel::<Result<Value, Failure>>(1);
    let call = Call::Plain {
        method: method.to_string(),
        params,
        then: Box::new(move |result| {
            let _ = answer.send(result);
        }),
    };
    if calls.send(call).is_err() {
        return Err(anyhow!("{method}: the daemon session is closed"));
    }
    match wait.recv_timeout(budget) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(Failure::Refused(error))) => Err(anyhow::Error::new(Refused {
            method: method.to_string(),
            error,
        })),
        Ok(Err(e)) => Err(anyhow!("{method}: {e}")),
        Err(e) => Err(anyhow!("{method}: no answer from the daemon ({e})")),
    }
}

/// Post one streamed listing and block for its answer, which is what both
/// doors do.
fn stream_on<C: StreamChunk>(
    calls: &async_mpsc::UnboundedSender<Call>,
    account: &str,
    mailbox: &str,
    budget: Duration,
) -> Result<C::Listing> {
    let method = C::METHOD;
    let (answer, wait) = sync_mpsc::sync_channel::<Result<C::Listing, Failure>>(1);
    let call = Call::Stream {
        account: account.to_string(),
        mailbox: mailbox.to_string(),
        deadline: std::time::Instant::now() + budget,
        budget,
        then: C::reply(Box::new(move |result| {
            let _ = answer.send(result);
        })),
    };
    if calls.send(call).is_err() {
        return Err(anyhow!("{method}: the daemon session is closed"));
    }
    match wait.recv_timeout(budget + STREAM_ANSWER_GRACE) {
        Ok(Ok(listing)) => Ok(listing),
        Ok(Err(Failure::Refused(error))) => Err(anyhow::Error::new(Refused {
            method: method.to_string(),
            error,
        })),
        Ok(Err(e)) => Err(anyhow!("{method}: {e}")),
        Err(e) => Err(anyhow!("{method}: no answer from the daemon ({e})")),
    }
}

/// One streamed listing on the session thread (#0138): the call, the rows it
/// collects, and the caller still waiting for an answer, for either kind of
/// stream (#0142).
struct StreamCall<C: StreamChunk> {
    account: String,
    mailbox: String,
    deadline: tokio::time::Instant,
    budget: Duration,
    /// `None` once the caller has been answered with a failure, after which
    /// the stream's rows are discarded until its finish arrives or the grace
    /// runs out; a caller answered with a listing leaves the stream at once.
    answer: Option<Reply<C::Listing>>,
}

impl<C: StreamChunk> StreamCall<C> {
    fn new(
        account: String,
        mailbox: String,
        deadline: tokio::time::Instant,
        budget: Duration,
        then: Reply<C::Listing>,
    ) -> Self {
        StreamCall {
            account,
            mailbox,
            deadline,
            budget,
            answer: Some(then),
        }
    }

    /// Answer the caller, once; a second answer is dropped.
    fn reply(&mut self, result: Result<C::Listing, Failure>) {
        if let Some(then) = self.answer.take() {
            if let Err(ref e) = result {
                warn!("[tui] {} failed: {e}", C::METHOD);
            }
            then(result);
        }
    }

    /// Collect the stream until its rows are complete or it settles,
    /// publishing every notification that is not one of its rows, and answer
    /// `Some(reason)` when the connection was lost on the way.
    ///
    /// The stream is complete once the contiguous rows held reach the
    /// answer's `total` (at once for `total: 0`): the caller gets its listing
    /// then and the session thread serves the next call without waiting for
    /// the finish. The finish reaches only a subscribed connection, and a
    /// stream sent after a reconnect but before the client's `state.bootstrap`
    /// is served would otherwise wait out its deadline for a finish that never
    /// comes, with that bootstrap queued behind it. A finish that arrives
    /// later is published by the serve loop like any other notification, so
    /// its revision still reaches the watermark.
    ///
    /// The session thread serves no other call meanwhile, exactly as it serves
    /// none while one large `message.list` answer is in flight. Every other
    /// notification is published as it arrives, the stream's own finish
    /// included when it comes first, so each client's watermark sees its
    /// revision; a `state.resync_required` is published at once, and the
    /// `state.bootstrap` it provokes waits behind the stream.
    ///
    /// A stream that falls short (a failed or cancelled finish, a success
    /// short of `total`), breaks contiguity or overruns `total` answers an
    /// error; one that outlives its deadline is cancelled, and in both cases
    /// the thread reads on for the finish for at most [`STREAM_SETTLE_GRACE`].
    async fn serve(
        mut self,
        connection: &mut Connection,
        events: &sync_mpsc::Sender<Incoming>,
    ) -> Option<String> {
        if tokio::time::Instant::now() >= self.deadline {
            let timeout = self.timeout();
            self.reply(Err(timeout));
            return None;
        }
        let params = json!({"account": self.account, "mailbox": self.mailbox});
        let started = match connection.call(C::METHOD, params).await {
            Ok(started) => started,
            Err(ClientError::Rpc(error)) => {
                self.reply(Err(Failure::Refused(error)));
                return None;
            }
            // A connection that broke here is noticed by the next read of the
            // serve loop, which is where a lost connection is handled.
            Err(other) => {
                self.reply(Err(Failure::Other(format!("{other}"))));
                return None;
            }
        };
        let started: MessageListStreamStarted = match serde_json::from_value(started) {
            Ok(started) => started,
            Err(e) => {
                self.reply(Err(Failure::Protocol(format!(
                    "the {} answer did not decode: {e}",
                    C::METHOD
                ))));
                return None;
            }
        };
        let id = started.operation_id.clone();
        let mut rows = RowsCollector::<C>::new(started);
        if rows.complete() {
            self.reply(Ok(rows.into_listing()));
            return None;
        }
        // Set once the caller has been answered with a failure: how long to
        // keep reading for the finish before serving the next call anyway.
        let mut settle_by: Option<tokio::time::Instant> = None;

        loop {
            let wake = settle_by.unwrap_or(self.deadline);
            tokio::select! {
                inbound = connection.next_inbound() => {
                    // A chunk arrives typed when the connection decoded it
                    // from its bytes, and as a generic notification when it
                    // was spelled otherwise or did not decode, which the
                    // collector then decodes or refuses.
                    let Some(inbound) = inbound else {
                        self.reply(Err(Failure::Other(
                            "the daemon closed the connection before the stream finished"
                                .to_string(),
                        )));
                        return Some("the daemon closed the connection".to_string());
                    };
                    let pushed = match C::from_inbound(inbound) {
                        // The caller was answered with a failure: the rows
                        // still on their way are discarded until the finish.
                        Ok(_) if self.answer.is_none() => continue,
                        Ok(chunk) => rows.push(chunk),
                        Err(Inbound::Notification(notification))
                            if notification.method == C::NOTIFICATION =>
                        {
                            if self.answer.is_none() {
                                continue;
                            }
                            rows.push_params(notification.params)
                        }
                        Err(Inbound::Notification(notification)) => {
                            let finish = finish_payload(&notification, &id);
                            publish(events, notification);
                            if let Some(payload) = finish {
                                let result = rows.finish(&payload);
                                self.reply(result);
                                return None;
                            }
                            continue;
                        }
                        // A typed chunk of the other kind of stream, which
                        // this one does not await.
                        Err(Inbound::Rows(_) | Inbound::Conversations(_)) => {
                            drop_rows();
                            continue;
                        }
                    };
                    match pushed {
                        Err(failure) => {
                            self.abandon(connection, &id, failure, &mut settle_by).await;
                        }
                        Ok(true) if rows.complete() => {
                            self.reply(Ok(rows.into_listing()));
                            return None;
                        }
                        Ok(_) => {}
                    }
                }
                _ = tokio::time::sleep_until(wake) => {
                    if settle_by.is_some() {
                        warn!(
                            "[tui] the {} operation {id} sent no finish after its cancel; \
                             serving the next call",
                            C::METHOD
                        );
                        return None;
                    }
                    let timeout = self.timeout();
                    self.abandon(connection, &id, timeout, &mut settle_by).await;
                }
            }
        }
    }

    /// The failure a stream that outlived its budget answers.
    ///
    /// "went unanswered" is the phrase [`ClientError::Timeout`] uses, which a
    /// client that classifies a failure by its text (the desktop's
    /// `GuiError::from_call_text`) reads as a timeout.
    fn timeout(&self) -> Failure {
        Failure::Other(format!(
            "the listing of {}/{} went unanswered within {}s; the stream was cancelled",
            self.account,
            self.mailbox,
            self.budget.as_secs_f64()
        ))
    }

    /// Give up on the stream: answer the caller with `failure`, cancel the
    /// operation so the daemon stops sending rows nobody will use, and give
    /// its finish [`STREAM_SETTLE_GRACE`] to arrive.
    async fn abandon(
        &mut self,
        connection: &mut Connection,
        id: &str,
        failure: Failure,
        settle_by: &mut Option<tokio::time::Instant>,
    ) {
        self.reply(Err(failure));
        // A refusal here is an operation that settled on its own in the
        // meantime, whose finish is on its way regardless.
        if let Err(e) = connection
            .call("operation.cancel", json!({"operation_id": id}))
            .await
        {
            debug!("[tui] cancelling the stream {id}: {e}");
        }
        *settle_by = Some(tokio::time::Instant::now() + STREAM_SETTLE_GRACE);
    }
}

/// The `operation.finished` payload of `id`, when `notification` is one.
fn finish_payload(notification: &mp_protocol::Notification, id: &str) -> Option<Value> {
    let params = &notification.params;
    (notification.method == METHOD_STATE_EVENT
        && params["kind"].as_str() == Some(mp_protocol::events::KIND_OPERATION_FINISHED)
        && params["payload"]["operation_id"].as_str() == Some(id))
    .then(|| params["payload"].clone())
}

/// The rows of one streamed listing, checked as they arrive (#0138), generic
/// over the kind of chunk (#0142).
///
/// The stream is contiguous by contract: each chunk starts where the last one
/// ended and none runs past the answer's `total`, and a success carries exactly
/// `total` rows. A stream that breaks any of the three is a protocol error and
/// no listing, so the caller keeps the list it held.
struct RowsCollector<C: StreamChunk> {
    started: MessageListStreamStarted,
    rows: Vec<C::Row>,
}

impl<C: StreamChunk> RowsCollector<C> {
    fn new(started: MessageListStreamStarted) -> Self {
        let capacity = usize::try_from(started.total).unwrap_or(0).min(1 << 20);
        RowsCollector {
            started,
            rows: Vec::with_capacity(capacity),
        }
    }

    /// Fold one typed chunk in, answering `false` for a chunk of another
    /// stream, which is dropped.
    ///
    /// The chunk is typed whole (PERSO-106): the connection decoded it from
    /// its bytes, so a row is never a `Value` on the way, and a chunk with a
    /// row that does not decode never gets here (see
    /// [`RowsCollector::push_params`]). A field a newer daemon adds is
    /// ignored and one it omits defaults.
    fn push(&mut self, chunk: C) -> Result<bool, Failure> {
        let id = &self.started.operation_id;
        if chunk.operation_id() != id {
            return Ok(false);
        }
        let offset = chunk.offset();
        let held = self.rows.len() as u64;
        let what = C::NOTIFICATION;
        if offset != held {
            return Err(Failure::Protocol(format!(
                "a {what} chunk of operation {id} starts at offset {offset}, \
                 where the stream is at {held}"
            )));
        }
        let rows = chunk.into_rows();
        if held + rows.len() as u64 > self.started.total {
            return Err(Failure::Protocol(format!(
                "a {what} chunk of operation {id} runs past the announced total of {}",
                self.started.total
            )));
        }
        self.rows.extend(rows);
        Ok(true)
    }

    /// Fold in a chunk the connection handed over generically, one spelled
    /// otherwise than the daemon spells it or one that does not decode.
    ///
    /// A chunk of this stream that does not decode is a protocol error, as a
    /// gap is: dropping it would leave a hole the next chunk's offset reports
    /// anyway, and blanking the offending row would hand over a listing the
    /// daemon never sent.
    fn push_params(&mut self, params: Value) -> Result<bool, Failure> {
        let id = &self.started.operation_id;
        if params["operation_id"].as_str() != Some(id.as_str()) {
            return Ok(false);
        }
        match serde_json::from_value::<C>(params) {
            Ok(chunk) => self.push(chunk),
            Err(e) => Err(Failure::Protocol(format!(
                "a {} chunk of operation {id} did not decode: {e}",
                C::NOTIFICATION
            ))),
        }
    }

    /// Whether the contiguous rows held reach the announced `total`, which
    /// [`RowsCollector::push`] never lets them exceed.
    fn complete(&self) -> bool {
        self.rows.len() as u64 == self.started.total
    }

    /// The listing the rows held make up.
    fn into_listing(self) -> C::Listing {
        C::listing(self.started, self.rows)
    }

    /// The listing a `succeeded` finish completes, or why there is none.
    ///
    /// Reached only for a stream still short of `total`, since a complete one
    /// is answered before its finish is read.
    ///
    /// A failed or cancelled finish answers the error it carries as a
    /// refusal, so its `data` (a `frame_too_large`'s `{limit, seen}`) reaches
    /// the caller through [`refusal`].
    fn finish(self, payload: &Value) -> Result<C::Listing, Failure> {
        let id = &self.started.operation_id;
        match payload["state"].as_str() {
            Some("succeeded") => {
                let held = self.rows.len() as u64;
                if held != self.started.total {
                    return Err(Failure::Protocol(format!(
                        "operation {id} succeeded with {held} rows where the stream announced {}",
                        self.started.total
                    )));
                }
                Ok(self.into_listing())
            }
            state => {
                let state = state.unwrap_or("without a state");
                match serde_json::from_value::<RpcError>(payload["error"].clone()) {
                    Ok(error) => Err(Failure::Refused(error)),
                    Err(_) => Err(Failure::Protocol(format!(
                        "operation {id} finished {state} and carried no error"
                    ))),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::OnceLock;

    use serde_json::json;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    use super::*;

    /// The socket the scripted daemon listens on, which a [`Connector`] of
    /// plain function pointers can only reach through a static.
    static SOCKET: OnceLock<PathBuf> = OnceLock::new();

    fn open() -> Pin<Box<dyn Future<Output = Connection> + Send>> {
        Box::pin(async {
            Connection::connect(SOCKET.get().expect("the socket is set"))
                .await
                .expect("the scripted daemon listens")
        })
    }

    /// No second connection: the test ends with the first.
    const REOPEN: ReopenSession = || Box::pin(async { None });

    /// A refusal keeps its `data` through the session thread, and its text is
    /// the one every caller already reads (#0131).
    #[test]
    fn a_refusal_keeps_its_data_and_its_text() {
        let dir = std::env::temp_dir().join(format!("mp-client-session-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch dir");
        let path = dir.join("d.sock");
        let _ = std::fs::remove_file(&path);
        SOCKET.set(path.clone()).expect("set once");

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime");
        let listener = runtime.block_on(async { UnixListener::bind(&path).expect("bind") });
        let script = std::thread::spawn(move || {
            runtime.block_on(async move {
                let (stream, _) = listener.accept().await.expect("accept");
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                let request: Value =
                    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
                let answer = json!({"jsonrpc": "2.0", "id": request["id"], "error": {
                    "code": -32010, "message": "line 2: no",
                    "data": {"account": "a", "id": "x", "path": "/p/x.md", "diagnostics": []},
                }});
                let mut frame = serde_json::to_vec(&answer).unwrap();
                frame.push(b'\n');
                write.write_all(&frame).await.unwrap();
                // Hold the socket open until the session closes it.
                let _ = lines.next_line().await;
            })
        });

        let session = Session::connect(Connector {
            open,
            reopen: REOPEN,
        })
        .expect("a session");
        let error = session
            .call_within("draft.approve", json!({}), Duration::from_secs(5))
            .expect_err("refused");
        assert_eq!(
            format!("{error:#}"),
            "draft.approve: the daemon refused the call: line 2: no (-32010)"
        );
        let refused = refusal(&error).expect("a typed refusal");
        assert_eq!(refused.code, -32010);
        assert_eq!(
            refused.data.as_ref().map(|d| d["path"].clone()),
            Some(json!("/p/x.md"))
        );
        assert!(refusal(&anyhow!("x: the daemon session is closed")).is_none());
        drop(session);
        script.join().expect("the script ran");
    }

    // -----------------------------------------------------------------------
    // The streamed listing (#0138), over a canned daemon
    // -----------------------------------------------------------------------

    /// The operation id every canned stream runs under.
    const OP: &str = "8f2c41d6b0e94a7fa3c5d81e6b0947fc";

    /// A canned daemon on a socket of its own: it accepts one connection and
    /// answers each request with the frames its script returns, recording
    /// every request it saw.
    struct Canned {
        path: PathBuf,
        seen: std::sync::Arc<std::sync::Mutex<Vec<Value>>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Canned {
        /// A daemon that answers `message.list_stream` with the head of a
        /// `total`-row listing followed by `on_stream`, `operation.cancel` with
        /// its answer followed by `on_cancel`, and anything else with an echo.
        fn new(name: &str, total: u64, on_stream: Vec<Value>, on_cancel: Vec<Value>) -> Canned {
            Canned::scripted(name, total, on_stream, on_cancel, Vec::new())
        }

        /// [`Canned::new`], with `on_other` written after the echo of every
        /// request that is neither a stream nor a cancel.
        fn scripted(
            name: &str,
            total: u64,
            on_stream: Vec<Value>,
            on_cancel: Vec<Value>,
            on_other: Vec<Value>,
        ) -> Canned {
            let dir = std::env::temp_dir()
                .join(format!("mp-client-stream-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("a scratch dir");
            let path = dir.join("d.sock");
            let _ = std::fs::remove_file(&path);
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            let listener = runtime.block_on(async { UnixListener::bind(&path).expect("bind") });
            let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let log = std::sync::Arc::clone(&seen);
            let thread = std::thread::spawn(move || {
                runtime.block_on(async move {
                    let (stream, _) = listener.accept().await.expect("accept");
                    let (read, mut write) = stream.into_split();
                    let mut lines = BufReader::new(read).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let request: Value = serde_json::from_str(&line).expect("a request");
                        log.lock().expect("the log").push(request.clone());
                        let mut frames = Vec::new();
                        match request["method"].as_str() {
                            Some("message.list_stream" | "message.list_conversations") => {
                                frames.push(answer(
                                    &request,
                                    json!({"operation_id": OP, "account": "work",
                                           "mailbox": "inbox", "total": total}),
                                ));
                                frames.extend(on_stream.iter().cloned());
                            }
                            Some("operation.cancel") => {
                                frames.push(answer(
                                    &request,
                                    json!({"operation_id": OP, "state": "cancelled"}),
                                ));
                                frames.extend(on_cancel.iter().cloned());
                            }
                            other => {
                                frames.push(answer(&request, json!({"echo": other})));
                                frames.extend(on_other.iter().cloned());
                            }
                        }
                        for frame in frames {
                            // A string is a frame written verbatim, for a
                            // spelling `serde_json` would not produce.
                            let mut bytes = match frame {
                                Value::String(raw) => raw.into_bytes(),
                                other => serde_json::to_vec(&other).expect("encodes"),
                            };
                            bytes.push(b'\n');
                            if write.write_all(&bytes).await.is_err() {
                                return;
                            }
                        }
                    }
                })
            });
            Canned {
                path,
                seen,
                thread: Some(thread),
            }
        }

        /// A session whose first connect is to this daemon.
        fn session(&self) -> Session {
            let path = self.path.clone();
            Session::start(
                move || -> Pin<Box<dyn Future<Output = Connection> + Send>> {
                    Box::pin(async move {
                        Connection::connect(&path)
                            .await
                            .expect("the canned daemon listens")
                    })
                },
                REOPEN,
            )
            .expect("a session")
        }

        /// The methods the daemon was asked for, in order.
        fn methods(&self) -> Vec<String> {
            self.seen
                .lock()
                .expect("the log")
                .iter()
                .map(|request| request["method"].as_str().unwrap_or_default().to_string())
                .collect()
        }

        /// Close `session` and wait for the daemon's thread to see it go.
        fn finish(mut self, session: Session) {
            drop(session);
            if let Some(thread) = self.thread.take() {
                thread.join().expect("the canned daemon ran");
            }
        }
    }

    fn answer(request: &Value, result: Value) -> Value {
        json!({"jsonrpc": "2.0", "id": request["id"], "result": result})
    }

    /// A `message.rows` chunk of [`OP`] carrying rows with these ids.
    fn rows(offset: u64, ids: &[i64]) -> Value {
        let rows: Vec<Value> = ids
            .iter()
            .map(|id| json!({"id": id, "uid": id, "subject": format!("row {id}")}))
            .collect();
        json!({"jsonrpc": "2.0", "method": "message.rows",
               "params": {"offset": offset, "operation_id": OP, "rows": rows}})
    }

    /// A `message.conversations` chunk of [`OP`] carrying conversations whose
    /// `latest` rows have these ids.
    fn conversations(offset: u64, ids: &[i64]) -> Value {
        let rows: Vec<Value> = ids
            .iter()
            .map(|id| {
                json!({"count": 2, "latest": {"id": id, "subject": format!("row {id}")},
                       "member_ids": [id], "thread_id": format!("<t{id}@x>")})
            })
            .collect();
        json!({"jsonrpc": "2.0", "method": "message.conversations",
               "params": {"offset": offset, "operation_id": OP, "rows": rows}})
    }

    /// [`conversations`], written verbatim with spaces, so the connection
    /// hands it over generically.
    fn spaced_conversations(offset: u64, ids: &[i64]) -> Value {
        let rows: Vec<String> = ids
            .iter()
            .map(|id| format!(r#"{{"latest": {{"id": {id}}}, "thread_id": "<t{id}@x>"}}"#))
            .collect();
        Value::String(format!(
            r#"{{"jsonrpc": "2.0", "method": "message.conversations", "params": {{"offset": {offset}, "operation_id": "{OP}", "rows": [{}]}}}}"#,
            rows.join(", ")
        ))
    }

    /// [`rows`], written verbatim with spaces after every separator, so the
    /// connection cannot take its typed path and hands it over generically.
    fn spaced_rows(offset: u64, ids: &[i64]) -> Value {
        let rows: Vec<String> = ids
            .iter()
            .map(|id| format!(r#"{{"id": {id}, "uid": {id}, "subject": "row {id}"}}"#))
            .collect();
        Value::String(format!(
            r#"{{"jsonrpc": "2.0", "method": "message.rows", "params": {{"offset": {offset}, "operation_id": "{OP}", "rows": [{}]}}}}"#,
            rows.join(", ")
        ))
    }

    /// A `message.rows` chunk of [`OP`] at `offset` whose params are `params`
    /// beside the operation id, for a chunk that does not decode.
    fn raw_rows(params: Value) -> Value {
        let mut params = params;
        params["operation_id"] = json!(OP);
        json!({"jsonrpc": "2.0", "method": "message.rows", "params": params})
    }

    fn event(revision: u64, kind: &str, payload: Value) -> Value {
        json!({"jsonrpc": "2.0", "method": "state.event", "params": {
            "instance_id": "i", "revision": revision, "kind": kind, "payload": payload,
        }})
    }

    /// An event that is not about the stream, which must be published.
    fn unrelated(revision: u64) -> Value {
        event(
            revision,
            "state.invalidate",
            json!({"resource": "mailbox:work/archive", "scope": {"query": "counts"}}),
        )
    }

    fn finished(revision: u64, payload: Value) -> Value {
        event(revision, "operation.finished", payload)
    }

    fn succeeded(revision: u64, total: u64) -> Value {
        finished(
            revision,
            json!({"operation_id": OP, "state": "succeeded",
                   "result": {"account": "work", "mailbox": "inbox", "total": total}}),
        )
    }

    /// The kinds of every event published so far.
    fn published(events: &Subscription) -> Vec<String> {
        let mut kinds = Vec::new();
        while let Ok(incoming) = events.recv_timeout(Duration::from_millis(200)) {
            if let Incoming::Event(envelope) = incoming {
                kinds.push(envelope.kind);
            }
        }
        kinds
    }

    /// The chunks fold into one listing in order, the head is the answer's,
    /// every other notification is published as it arrives, the stream's own
    /// finish included, and the session serves the next call.
    #[test]
    fn a_stream_collects_into_one_listing_and_publishes_everything_else() {
        let daemon = Canned::new(
            "ok",
            3,
            vec![
                rows(0, &[3, 2]),
                unrelated(5),
                rows(2, &[1]),
                succeeded(6, 3),
            ],
            Vec::new(),
        );
        let mut session = daemon.session();
        let events = session.events().expect("the event stream");

        let listing = session
            .list_stream_within("work", "inbox", Duration::from_secs(10))
            .expect("a listing");
        assert_eq!(
            (listing.account.as_str(), listing.mailbox.as_str()),
            ("work", "inbox")
        );
        assert_eq!(listing.total, 3);
        assert_eq!(
            listing
                .messages
                .iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            vec![3, 2, 1]
        );
        assert_eq!(listing.messages[2].subject, "row 1");

        assert_eq!(
            session.call("account.list", json!({})).expect("served"),
            json!({"echo": "account.list"})
        );
        assert_eq!(
            published(&events),
            vec![
                "state.invalidate".to_string(),
                "operation.finished".to_string()
            ]
        );
        assert_eq!(daemon.methods(), ["message.list_stream", "account.list"]);
        let request = daemon.seen.lock().expect("the log")[0].clone();
        assert_eq!(
            request["params"],
            json!({"account": "work", "mailbox": "inbox"})
        );
        daemon.finish(session);
    }

    /// A chunk spelled otherwise than the daemon spells it misses the
    /// connection's typed path and still folds in, in order, beside typed ones.
    #[test]
    fn a_chunk_spelled_otherwise_still_collects() {
        let daemon = Canned::new(
            "spaced",
            3,
            vec![rows(0, &[3]), spaced_rows(1, &[2, 1])],
            Vec::new(),
        );
        let session = daemon.session();
        let listing = session
            .list_stream_within("work", "inbox", Duration::from_secs(10))
            .expect("a listing");
        assert_eq!(
            listing
                .messages
                .iter()
                .map(|row| (row.id, row.subject.as_str()))
                .collect::<Vec<_>>(),
            vec![(3, "row 3"), (2, "row 2"), (1, "row 1")]
        );
        assert_eq!(daemon.methods(), ["message.list_stream"]);
        daemon.finish(session);
    }

    /// A stream whose rows reach `total` answers its listing at once, with no
    /// wait for a finish that an unsubscribed connection (one that reconnected
    /// and has not bootstrapped yet) never receives, sends no cancel, and
    /// leaves the session serving the next call; `total: 0` answers before any
    /// chunk.
    #[test]
    fn a_complete_stream_answers_without_its_finish() {
        let cases: [(&str, u64, Vec<Value>, Vec<i64>); 2] = [
            (
                "nofinish",
                3,
                vec![rows(0, &[3, 2]), rows(2, &[1])],
                vec![3, 2, 1],
            ),
            ("empty", 0, Vec::new(), Vec::new()),
        ];
        for (name, total, frames, ids) in cases {
            let daemon = Canned::new(name, total, frames, Vec::new());
            let session = daemon.session();
            let asked = std::time::Instant::now();
            let listing = session
                .list_stream_within("work", "inbox", Duration::from_secs(10))
                .expect(name);
            let waited = asked.elapsed();
            assert!(
                waited < Duration::from_secs(1),
                "{name}: answered at once, not at the deadline, after {waited:?}"
            );
            assert_eq!(listing.total, total, "{name}");
            assert_eq!(
                listing
                    .messages
                    .iter()
                    .map(|row| row.id)
                    .collect::<Vec<_>>(),
                ids,
                "{name}"
            );
            assert_eq!(
                session.call("account.list", json!({})).expect("served"),
                json!({"echo": "account.list"}),
                "{name}: the session serves the next call"
            );
            assert_eq!(
                daemon.methods(),
                ["message.list_stream", "account.list"],
                "{name}: a complete stream is not cancelled"
            );
            daemon.finish(session);
        }
    }

    /// A finish that arrives after the complete stream was answered is
    /// published like any other event, revision and all, and a stray chunk of
    /// the answered stream is dropped rather than published.
    #[test]
    fn a_finish_after_the_answer_is_published() {
        let daemon = Canned::scripted(
            "late",
            2,
            vec![rows(0, &[2, 1])],
            Vec::new(),
            vec![rows(2, &[]), succeeded(6, 2)],
        );
        let mut session = daemon.session();
        let events = session.events().expect("the event stream");

        let listing = session
            .list_stream_within("work", "inbox", Duration::from_secs(10))
            .expect("a listing");
        assert_eq!(
            listing
                .messages
                .iter()
                .map(|row| row.id)
                .collect::<Vec<_>>(),
            vec![2, 1]
        );
        // The finish is written only after this call's echo, so it reaches the
        // session after the listing was answered.
        assert_eq!(
            session.call("account.list", json!({})).expect("served"),
            json!({"echo": "account.list"})
        );
        let mut seen = Vec::new();
        while let Ok(incoming) = events.recv_timeout(Duration::from_millis(200)) {
            match incoming {
                Incoming::Event(envelope) => seen.push((
                    envelope.kind,
                    envelope.revision,
                    envelope.payload["operation_id"].clone(),
                )),
                other => panic!("only the finish is published, got {other:?}"),
            }
        }
        assert_eq!(seen, vec![("operation.finished".to_string(), 6, json!(OP))]);
        assert_eq!(daemon.methods(), ["message.list_stream", "account.list"]);
        daemon.finish(session);
    }

    /// A gap in `offset`, rows past `total`, a success short of `total`, a
    /// chunk that does not decode and a failed finish each answer an error
    /// rather than a listing, and the session serves the next call once the
    /// stream's finish has arrived. The first four are protocol errors in
    /// [`ClientError::Protocol`]'s words, which the desktop classifies as such
    /// (PERSO-106); the failed finish is the daemon's refusal.
    #[test]
    fn a_broken_stream_answers_an_error_and_the_session_serves_on() {
        let too_large = finished(
            9,
            json!({"operation_id": OP, "state": "failed", "error": {
                "code": -32004, "message": "row 1 needs a 17000000-byte frame",
                "data": {"limit": 16777216, "seen": 17000000},
            }}),
        );
        let cases = [
            (
                "gap",
                3,
                vec![rows(0, &[3]), rows(2, &[1]), succeeded(9, 3)],
                "offset 2",
                true,
            ),
            (
                "past",
                1,
                vec![rows(0, &[3, 2]), succeeded(9, 1)],
                "past the announced total of 1",
                true,
            ),
            (
                "short",
                3,
                vec![rows(0, &[3, 2]), succeeded(9, 3)],
                "succeeded with 2 rows",
                false,
            ),
            (
                "badrow",
                2,
                vec![
                    raw_rows(json!({"offset": 0, "rows": [{"id": "three"}]})),
                    succeeded(9, 2),
                ],
                "did not decode",
                true,
            ),
            (
                "nooffset",
                2,
                vec![raw_rows(json!({"rows": []})), succeeded(9, 2)],
                "did not decode",
                true,
            ),
            (
                "spacedgap",
                3,
                vec![rows(0, &[3]), spaced_rows(2, &[1]), succeeded(9, 3)],
                "offset 2",
                true,
            ),
            (
                "failed",
                2,
                vec![rows(0, &[3]), too_large],
                "(-32004)",
                false,
            ),
        ];
        for (name, total, frames, says, cancels) in cases {
            let daemon = Canned::new(name, total, frames, Vec::new());
            let session = daemon.session();
            let error = session
                .list_stream_within("work", "inbox", Duration::from_secs(10))
                .expect_err(name);
            let text = format!("{error:#}");
            assert!(
                text.starts_with("message.list_stream: ") && text.contains(says),
                "{name}: {text}"
            );
            assert_eq!(
                text.contains("the daemon broke the protocol: "),
                name != "failed",
                "{name}: a broken stream is a protocol error, a refusal is not: {text}"
            );
            if name == "failed" {
                let refused = refusal(&error).expect("a failed finish is a typed refusal");
                assert_eq!(refused.code, -32004);
                assert_eq!(
                    refused.data,
                    Some(json!({"limit": 16777216, "seen": 17000000}))
                );
            }
            assert_eq!(
                session.call("account.list", json!({})).expect("served"),
                json!({"echo": "account.list"}),
                "{name}: the session serves the next call"
            );
            let methods = daemon.methods();
            assert_eq!(
                methods.contains(&"operation.cancel".to_string()),
                cancels,
                "{name}: a broken stream still running is cancelled: {methods:?}"
            );
            daemon.finish(session);
        }
    }

    /// A conversation stream collects through the same collector: typed and
    /// generically handed chunks fold in order into one listing, a stray
    /// `message.rows` chunk is dropped rather than published, every other
    /// notification is published, and the session serves the next call
    /// (#0142).
    #[test]
    fn a_conversation_stream_collects_into_one_listing() {
        let daemon = Canned::new(
            "conversations",
            3,
            vec![
                conversations(0, &[3, 2]),
                unrelated(5),
                rows(0, &[9]),
                spaced_conversations(2, &[1]),
                succeeded(6, 3),
            ],
            Vec::new(),
        );
        let mut session = daemon.session();
        let events = session.events().expect("the event stream");

        let listing = session
            .list_conversations_within("work", "inbox", Duration::from_secs(10))
            .expect("a listing");
        assert_eq!(
            (listing.account.as_str(), listing.mailbox.as_str()),
            ("work", "inbox")
        );
        assert_eq!(listing.total, 3);
        assert_eq!(
            listing
                .conversations
                .iter()
                .map(|row| (row.latest.id, row.thread_id.as_str()))
                .collect::<Vec<_>>(),
            vec![(3, "<t3@x>"), (2, "<t2@x>"), (1, "<t1@x>")]
        );
        assert_eq!(listing.conversations[0].count, 2);
        assert_eq!(
            session.call("account.list", json!({})).expect("served"),
            json!({"echo": "account.list"})
        );
        assert_eq!(
            published(&events),
            vec![
                "state.invalidate".to_string(),
                "operation.finished".to_string()
            ]
        );
        assert_eq!(
            daemon.methods(),
            ["message.list_conversations", "account.list"]
        );
        daemon.finish(session);
    }

    /// A session served in process answers `list_conversations` from its
    /// door's override, and from the trait's refusal when the door has none.
    #[test]
    fn a_served_session_asks_its_door_for_conversations() {
        struct Door(bool);
        impl crate::queries::Queries for Door {
            fn call(&self, method: &str, _params: Value) -> Result<Value> {
                Err(anyhow!("{method}: not served"))
            }
            fn list_conversations(
                &self,
                account: &str,
                mailbox: &str,
            ) -> Result<ConversationListing> {
                if !self.0 {
                    return Err(anyhow!("{METHOD_MESSAGE_LIST_CONVERSATIONS}: refused"));
                }
                Ok(ConversationListing {
                    account: account.to_string(),
                    mailbox: mailbox.to_string(),
                    total: 0,
                    conversations: Vec::new(),
                })
            }
        }
        let served = Session::serving(|| Door(true));
        let listing = served
            .list_conversations("work", "inbox")
            .expect("the door's listing");
        assert_eq!((listing.account.as_str(), listing.total), ("work", 0));
        let refused = Session::serving(|| Door(false));
        let error = refused
            .list_conversations("work", "inbox")
            .expect_err("refused");
        assert!(
            format!("{error:#}").starts_with("message.list_conversations: "),
            "{error:#}"
        );
    }

    /// A conversation stream that breaks contiguity, overruns its total or
    /// carries a chunk that does not decode answers a protocol error naming
    /// `message.conversations`, is cancelled, and leaves the session serving.
    #[test]
    fn a_broken_conversation_stream_answers_an_error() {
        let cases = [
            (
                "cgap",
                3,
                vec![
                    conversations(0, &[3]),
                    conversations(2, &[1]),
                    succeeded(9, 3),
                ],
                "a message.conversations chunk of operation",
            ),
            (
                "cpast",
                1,
                vec![conversations(0, &[3, 2]), succeeded(9, 1)],
                "past the announced total of 1",
            ),
            (
                "cbad",
                2,
                vec![
                    json!({"jsonrpc": "2.0", "method": "message.conversations",
                           "params": {"offset": 0, "operation_id": OP, "rows": [{"count": "x"}]}}),
                    succeeded(9, 2),
                ],
                "did not decode",
            ),
        ];
        for (name, total, frames, says) in cases {
            let daemon = Canned::new(name, total, frames, Vec::new());
            let session = daemon.session();
            let error = session
                .list_conversations_within("work", "inbox", Duration::from_secs(10))
                .expect_err(name);
            let text = format!("{error:#}");
            assert!(
                text.starts_with("message.list_conversations: ")
                    && text.contains("the daemon broke the protocol: ")
                    && text.contains(says),
                "{name}: {text}"
            );
            assert_eq!(
                session.call("account.list", json!({})).expect("served"),
                json!({"echo": "account.list"}),
                "{name}"
            );
            assert!(
                daemon.methods().contains(&"operation.cancel".to_string()),
                "{name}: the stream still running is cancelled"
            );
            daemon.finish(session);
        }
    }

    /// A conversation stream past its deadline is cancelled and answers the
    /// timeout, as the flat stream does.
    #[test]
    fn a_conversation_stream_past_its_deadline_is_cancelled() {
        let daemon = Canned::new(
            "cdeadline",
            5,
            vec![conversations(0, &[5, 4])],
            vec![finished(
                8,
                json!({"operation_id": OP, "state": "cancelled", "error": {
                    "code": -32008, "message": "cancelled", "data": {"operation_id": OP},
                }}),
            )],
        );
        let session = daemon.session();
        let error = session
            .list_conversations_within("work", "inbox", Duration::from_millis(300))
            .expect_err("the stream never finishes on its own");
        let text = format!("{error:#}");
        assert!(
            text.starts_with("message.list_conversations: ") && text.contains("went unanswered"),
            "{text}"
        );
        assert_eq!(
            session.call("account.list", json!({})).expect("served"),
            json!({"echo": "account.list"})
        );
        assert_eq!(
            daemon.methods(),
            [
                "message.list_conversations",
                "operation.cancel",
                "account.list"
            ]
        );
        daemon.finish(session);
    }

    /// A deadline that passes mid-stream sends `operation.cancel`, answers the
    /// caller with a timeout at the deadline rather than at its own
    /// `recv_timeout`, discards the late rows, publishes everything else, and
    /// leaves the session serving the next call once the finish arrives.
    #[test]
    fn a_stream_past_its_deadline_is_cancelled_and_the_session_serves_on() {
        let daemon = Canned::new(
            "deadline",
            5,
            vec![rows(0, &[5, 4])],
            vec![
                rows(2, &[3]),
                unrelated(7),
                finished(
                    8,
                    json!({"operation_id": OP, "state": "cancelled", "error": {
                        "code": -32008, "message": "cancelled", "data": {"operation_id": OP},
                    }}),
                ),
            ],
        );
        let mut session = daemon.session();
        let events = session.events().expect("the event stream");

        let asked = std::time::Instant::now();
        let error = session
            .list_stream_within("work", "inbox", Duration::from_millis(300))
            .expect_err("the stream never finishes on its own");
        let waited = asked.elapsed();
        let text = format!("{error:#}");
        assert!(text.contains("within 0.3s"), "{text}");
        assert!(
            text.contains("went unanswered"),
            "the phrase a client reads as a timeout: {text}"
        );
        assert!(
            waited < Duration::from_millis(300) + STREAM_ANSWER_GRACE,
            "answered by the session thread at the deadline, after {waited:?}"
        );

        assert_eq!(
            session.call("account.list", json!({})).expect("served"),
            json!({"echo": "account.list"})
        );
        assert_eq!(
            daemon.methods(),
            ["message.list_stream", "operation.cancel", "account.list"]
        );
        let cancel = daemon.seen.lock().expect("the log")[1].clone();
        assert_eq!(cancel["params"], json!({"operation_id": OP}));
        assert_eq!(
            published(&events),
            vec![
                "state.invalidate".to_string(),
                "operation.finished".to_string()
            ]
        );
        daemon.finish(session);
    }
}
