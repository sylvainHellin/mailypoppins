//! The deadline of every IMAP command after login (PERSO-394): a connection
//! that sends nothing for [`limit`] while a command waits on it fails that
//! command, and every later one on it, instead of hanging the account's turn.
//!
//! The deadline is on silence, not on the command: the clock starts when a
//! read or a write finds the connection not ready and stops at the next byte
//! that moves either way, so a large FETCH that keeps receiving is never cut,
//! however long it runs. The bytes are counted on the TCP stream beneath TLS
//! ([`Raw`]), since TLS hands the stream above nothing until a record is
//! whole and a slow link may take longer than the limit to deliver one.
//! Only the IDLE wait is exempt
//! ([`super::ImapStream::exempt_from_silence`]): a server in IDLE is silent
//! by design until something changes, and `watch::idle_wait` bounds that wait
//! itself.
//!
//! The error names the server and the command the client was waiting on,
//! read from the last command line it wrote, and is sticky: the stream's
//! state is unknown after a cut mid-answer, so every later read or write
//! fails at once and the session pool drops the connection
//! ([`super::pool::PooledSession`]) instead of lending it out again.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

/// How long a command may wait on a connection that sends nothing, unless
/// `MAILYPOPPINS_IMAP_SILENCE_MS` says otherwise.
///
/// Two minutes, the read timeout of the Graph transport (`graph.rs`): far
/// beyond the seconds any server takes to start answering a command, even a
/// SEARCH or EXPUNGE on a large mailbox, and short enough that a hung
/// connection costs one tick, not the day.
pub(crate) const SILENCE_LIMIT: Duration = Duration::from_secs(120);

/// [`SILENCE_LIMIT`], or the milliseconds `MAILYPOPPINS_IMAP_SILENCE_MS`
/// names, for a test that runs a daemon against a server falling silent. An
/// unset, unparseable or zero value is the default.
pub(crate) fn limit() -> Duration {
    #[cfg(test)]
    if let Some(limit) = TEST_LIMIT.with(std::cell::Cell::get) {
        return limit;
    }
    std::env::var("MAILYPOPPINS_IMAP_SILENCE_MS")
        .ok()
        .and_then(|ms| ms.trim().parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .map_or(SILENCE_LIMIT, Duration::from_millis)
}

#[cfg(test)]
thread_local! {
    /// The limit of the connections a test dials on its own thread, which
    /// a process-wide variable could not give one test alone.
    static TEST_LIMIT: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

/// [`limit`] for the connections dialled on this thread until the guard
/// drops, for a test on a current-thread runtime.
#[cfg(test)]
pub(crate) fn limit_on_this_thread(limit: Duration) -> impl Drop {
    struct Restore(Option<Duration>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_LIMIT.with(|cell| cell.set(self.0));
        }
    }
    Restore(TEST_LIMIT.with(|cell| cell.replace(Some(limit))))
}

/// What a command that waited on a silent connection fails with, inside the
/// [`io::Error`] (kind `TimedOut`) the stream answers.
#[derive(Debug, Clone)]
pub struct WentSilent {
    /// The server, `host:port`.
    pub addr: String,
    /// The command the client was waiting on.
    pub step: String,
    pub limit: Duration,
}

impl std::fmt::Display for WentSilent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "IMAP server {} went silent: no answer to {} in {}s",
            self.addr,
            self.step,
            self.limit.as_secs_f64()
        )
    }
}

impl std::error::Error for WentSilent {}

/// The silence that ended an `async-imap` call: the stream's [`io::Error`],
/// which async-imap hands on as it came.
pub(crate) fn of_imap(error: &async_imap::error::Error) -> Option<&WentSilent> {
    match error {
        async_imap::error::Error::Io(io) => of_io(io),
        _ => None,
    }
}

fn of_io(io: &io::Error) -> Option<&WentSilent> {
    io.get_ref()?.downcast_ref::<WentSilent>()
}

/// An error worded for its reader, in the server's words
/// ([`super::words::server_words`]), that a silence ended: it reads as its
/// words, and [`went_silent`] still finds the silence in it.
#[derive(Debug)]
pub(crate) struct Worded {
    words: String,
    silence: WentSilent,
}

impl Worded {
    pub(crate) fn new(words: String, silence: WentSilent) -> Self {
        Self { words, silence }
    }
}

impl std::fmt::Display for Worded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.words)
    }
}

impl std::error::Error for Worded {}

/// The silence that ended `error`, wherever in its chain, as the stream
/// raised it: never read off a message's text, which a server's own
/// refusal could word the same way.
pub fn went_silent(error: &anyhow::Error) -> Option<WentSilent> {
    error.chain().find_map(|cause| {
        cause
            .downcast_ref::<WentSilent>()
            .or_else(|| cause.downcast_ref::<Worded>().map(|w| &w.silence))
            .or_else(|| cause.downcast_ref::<io::Error>().and_then(of_io))
            .or_else(|| {
                cause
                    .downcast_ref::<async_imap::error::Error>()
                    .and_then(of_imap)
            })
            .cloned()
            .or_else(|| went_silent(&cause.downcast_ref::<crate::ops::Unreached>()?.0))
    })
}

type Timer = Pin<Box<dyn Future<Output = ()> + Send + Sync>>;

/// A sleep on tokio's clock when a tokio runtime runs the caller, as the
/// daemon's do (and a test's paused clock then governs it), and on
/// async-std's otherwise, for a caller driven by a bare executor.
fn timer(limit: Duration) -> Timer {
    if tokio::runtime::Handle::try_current().is_ok() {
        Box::pin(tokio::time::sleep(limit))
    } else {
        Box::pin(async_std::task::sleep(limit))
    }
}

/// The TCP stream beneath TLS, counting the bytes that move on it either
/// way: TLS hands a read nothing until a whole record is in, so a slow link
/// dripping one record keeps the stream above it pending while bytes still
/// arrive, which is progress, not silence ([`Watch`]).
pub(super) struct Raw {
    inner: async_std::net::TcpStream,
    moved: Arc<AtomicU64>,
}

impl Raw {
    pub(super) fn new(inner: async_std::net::TcpStream) -> Self {
        Self {
            inner,
            moved: Arc::new(AtomicU64::new(0)),
        }
    }

    /// The count of bytes moved, for the [`Watch`] of the stream above.
    pub(super) fn moved(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.moved)
    }

    fn count(&self, poll: &Poll<io::Result<usize>>) {
        if let Poll::Ready(Ok(n)) = poll {
            self.moved.fetch_add(*n as u64, Ordering::Relaxed);
        }
    }
}

impl futures::io::AsyncRead for Raw {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let read = Pin::new(&mut self.inner).poll_read(cx, buf);
        self.count(&read);
        read
    }
}

impl futures::io::AsyncWrite for Raw {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.inner).poll_write(cx, buf);
        self.count(&written);
        written
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_close(cx)
    }
}

impl std::fmt::Debug for Raw {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Raw").field("inner", &self.inner).finish()
    }
}

/// The silence watch of one connection.
pub(super) struct Watch {
    /// The server, `host:port`, for the error.
    addr: String,
    limit: Duration,
    /// The bytes moved on the TCP stream beneath TLS ([`Raw`]), and the
    /// count when the clock last started: a count that moved since restarts
    /// it.
    moved: Arc<AtomicU64>,
    moved_at_start: u64,
    /// Running while the connection has made no progress since a read or a
    /// write found it not ready.
    timer: Option<Timer>,
    /// The command the client last wrote, which it is waiting on.
    step: String,
    /// The line the client is writing, up to its end.
    line: Vec<u8>,
    /// Bytes of a literal still to be written, which are no command line.
    literal_left: usize,
    /// Set while the client writes the rest of a line after a literal.
    continues: bool,
    /// Set by the IDLE wait.
    exempt: bool,
    /// Set once the limit passed: the connection is dead to the client.
    silent: bool,
}

impl Watch {
    pub(super) fn new(addr: String, limit: Duration, moved: Arc<AtomicU64>) -> Self {
        Self {
            addr,
            limit,
            moved,
            moved_at_start: 0,
            timer: None,
            step: "the greeting".to_string(),
            line: Vec::new(),
            literal_left: 0,
            continues: false,
            exempt: false,
            silent: false,
        }
    }

    pub(super) fn went_silent(&self) -> bool {
        self.silent
    }

    /// Stop or start the watch, around a wait that is silent by design.
    pub(super) fn exempt(&mut self, exempt: bool) {
        self.exempt = exempt;
        self.timer = None;
    }

    fn error(&self) -> io::Error {
        io::Error::new(
            io::ErrorKind::TimedOut,
            WentSilent {
                addr: self.addr.clone(),
                step: self.step.clone(),
                limit: self.limit,
            },
        )
    }

    /// Fail at once on a connection that already went silent.
    pub(super) fn before(&self) -> Option<io::Error> {
        self.silent.then(|| self.error())
    }

    /// Note the outcome of one read or write poll: progress, an error or
    /// end of stream stop the clock; not ready starts it, or fails the poll
    /// once it ran out.
    pub(super) fn after<T>(
        &mut self,
        cx: &mut Context<'_>,
        poll: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if poll.is_ready() {
            self.timer = None;
            return poll;
        }
        if self.exempt {
            return poll;
        }
        // Bytes that moved beneath TLS are progress the stream above has
        // not handed on yet: the clock starts again from them.
        let moved = self.moved.load(Ordering::Relaxed);
        if moved != self.moved_at_start {
            self.moved_at_start = moved;
            self.timer = None;
        }
        let limit = self.limit;
        let timer = self.timer.get_or_insert_with(|| timer(limit));
        match timer.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(()) => {
                self.timer = None;
                self.silent = true;
                log::warn!("{}", self.error());
                Poll::Ready(Err(self.error()))
            }
        }
    }

    /// Read the command the client is sending off the bytes it writes: a
    /// tagged line (`A0007 UID FETCH ...`) names its command, `DONE` ends an
    /// IDLE, and the bytes of a literal are skipped. async-imap writes a
    /// command in pieces (the tag, a space, the command, the line end), so
    /// the line is gathered until its end before it is read.
    pub(super) fn wrote(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            if self.literal_left > 0 {
                let skipped = self.literal_left.min(bytes.len());
                self.literal_left -= skipped;
                bytes = &bytes[skipped..];
                continue;
            }
            match bytes.iter().position(|&b| b == b'\n') {
                Some(end) => {
                    self.line.extend_from_slice(&bytes[..end]);
                    self.end_line();
                    bytes = &bytes[end + 1..];
                }
                None => {
                    self.line.extend_from_slice(bytes);
                    bytes = &[];
                }
            }
        }
    }

    /// Read one whole line the client wrote. The rest of a line after a
    /// literal continues its command and names none.
    fn end_line(&mut self) {
        let line = std::mem::take(&mut self.line);
        let line = String::from_utf8_lossy(&line);
        let line = line.trim_end_matches('\r');
        if !self.continues {
            if line.trim().eq_ignore_ascii_case("DONE") {
                self.step = "IDLE DONE".to_string();
            } else if let Some(step) = command_of(line) {
                self.step = step;
            }
        }
        self.literal_left = literal_announced(line).unwrap_or(0);
        self.continues = self.literal_left > 0;
    }
}

/// The command of a tagged command line: the word after the tag, with the
/// next one for a `UID` command.
fn command_of(line: &str) -> Option<String> {
    let mut words = line.split_ascii_whitespace();
    let tag = words.next()?;
    if !tag.starts_with(|c: char| c.is_ascii_alphabetic())
        || !tag[1..].chars().all(|c| c.is_ascii_digit())
        || tag.len() < 2
    {
        return None;
    }
    let verb = words.next()?.to_ascii_uppercase();
    if verb == "UID" {
        let next = words.next().unwrap_or_default().to_ascii_uppercase();
        return Some(format!("UID {next}"));
    }
    Some(verb)
}

/// The length of the literal a command line announces at its end
/// (`{123}` or `{123+}`), whose bytes the client writes next.
fn literal_announced(line: &str) -> Option<usize> {
    let line = line.trim_end_matches(['\r', '\n']);
    let open = line.strip_suffix('}')?.rfind('{')?;
    line[open + 1..line.len() - 1]
        .trim_end_matches('+')
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_step_is_the_command_the_client_last_wrote() {
        let mut watch = Watch::new(
            "imap.example.com:993".into(),
            Duration::from_secs(1),
            Arc::default(),
        );
        watch.wrote(b"A0004 UID FETCH 1:* (FLAGS)\r\n");
        assert_eq!(watch.step, "UID FETCH");
        watch.wrote(b"A0005 APPEND \"Sent\" (\\Seen) {12}\r\n");
        assert_eq!(watch.step, "APPEND");
        watch.wrote(b"A0006 NOOP x\r\n");
        watch.wrote(b"\r\n");
        assert_eq!(watch.step, "APPEND", "a literal's bytes are no command");
        watch.wrote(b"A0007 IDLE\r\n");
        watch.wrote(b"DONE\r\n");
        assert_eq!(watch.step, "IDLE DONE");
        watch.wrote(b"A0008 select INBOX\r\n");
        assert_eq!(watch.step, "SELECT");
    }

    #[test]
    fn a_command_written_in_pieces_is_read_whole() {
        // async-imap writes the tag, a space, the command and the line end
        // in four writes.
        let mut watch = Watch::new(
            "imap.example.com:993".into(),
            Duration::from_secs(1),
            Arc::default(),
        );
        for piece in [&b"A0004"[..], b" ", b"UID FETCH 7 BODY.PEEK[]", b"\r\n"] {
            watch.wrote(piece);
        }
        assert_eq!(watch.step, "UID FETCH");
        for piece in [&b"A0005"[..], b" ", b"APPEND \"Sent\" {5}", b"\r\n"] {
            watch.wrote(piece);
        }
        // The literal, then the line end that closes the command.
        watch.wrote(b"A0006");
        watch.wrote(b"\r\n");
        assert_eq!(watch.step, "APPEND");
        watch.wrote(b"A0007 NOOP\r\n");
        assert_eq!(watch.step, "NOOP");
    }

    #[test]
    fn literals_and_untagged_lines_name_no_command() {
        assert_eq!(literal_announced("A1 APPEND x {42+}\r\n"), Some(42));
        assert_eq!(literal_announced("A1 NOOP\r\n"), None);
        assert_eq!(command_of("* OK hello"), None);
        assert_eq!(
            command_of("A12 uid store 1 +FLAGS"),
            Some("UID STORE".into())
        );
    }

    #[test]
    fn a_silence_is_found_typed_and_never_in_text() {
        let watch = Watch::new(
            "imap.example.com:993".into(),
            Duration::from_millis(1500),
            Arc::default(),
        );
        let typed = anyhow::Error::new(watch.error()).context("listing");
        let silent = went_silent(&typed).expect("the typed silence");
        assert_eq!(silent.step, "the greeting");

        let mut watch = watch;
        watch.wrote(b"A0003 UID FETCH 1:* (FLAGS)\r\n");
        let imap = async_imap::error::Error::Io(watch.error());
        let worded = crate::imap_client::words::keeping_silence(
            &imap,
            anyhow::anyhow!(
                "Failed to fetch email: {}",
                super::super::words::server_words(&imap)
            ),
        );
        let silent = went_silent(&worded).expect("the silence kept typed");
        assert_eq!(silent.addr, "imap.example.com:993");
        assert_eq!(silent.step, "UID FETCH");
        assert_eq!(silent.limit, Duration::from_millis(1500));
        assert_eq!(
            worded.to_string(),
            "Failed to fetch email: io: IMAP server imap.example.com:993 went silent: \
             no answer to UID FETCH in 1.5s"
        );

        let flat = anyhow::anyhow!("Failed to fetch email: io: {}", watch.error());
        assert!(went_silent(&flat).is_none(), "text is no silence");
    }
}
