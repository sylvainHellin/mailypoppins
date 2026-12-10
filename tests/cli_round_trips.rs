//! How many requests and connections each one-shot command spends on the
//! daemon (PERSO perf campaign, unit D5).
//!
//! A command's output is pinned elsewhere, byte for byte against the
//! pre-daemon oracle (`tests/daemon_read_slice.rs`); this file pins its cost.
//! A counting proxy takes the daemon socket's own path, the way
//! `scripts/bench/perfbench.rs` measures `cli.*.round_trips`, and records the
//! method of every request line each connection writes. A test asserts the
//! list, so a failure names the request that should not be there.
//!
//! The proxy also reads the client's thread count from `/proc` as its first
//! request arrives, which is the threads the command started before it had
//! anything to say to the daemon.
//!
//! The proxy can also play an older daemon: it strips the parameters an older
//! build ignores from `mailbox.list` before they reach this one, which is what
//! a daemon that predates them answers. The listing must still print the same
//! bytes over the requests it took before.

mod support;

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tempfile::TempDir;

use support::parity::{assert_byte_identical, socket_path, DaemonFixture};
use support::read_fixture as fixture;

/// What one connection sent: the method of each request line, in order.
type Trace = Vec<Vec<String>>;

/// A line proxy between the client and the daemon's renamed socket.
struct Proxy {
    trace: Arc<Mutex<Trace>>,
    /// The client's thread count at each connection's first request.
    threads: Arc<Mutex<Vec<usize>>>,
    stop: Arc<AtomicBool>,
    listen: PathBuf,
    real: PathBuf,
}

impl Proxy {
    /// Move the daemon's socket aside and listen on its path. `old_daemon`
    /// strips the parameters an older daemon does not read.
    fn start(root: &Path, old_daemon: bool) -> Proxy {
        let listen = socket_path(root);
        let real = listen.with_file_name("daemon.real.sock");
        std::fs::rename(&listen, &real).expect("move the daemon socket aside");
        let listener = UnixListener::bind(&listen).expect("bind the proxy");
        listener
            .set_nonblocking(true)
            .expect("a non-blocking listener");
        let trace = Arc::new(Mutex::new(Trace::new()));
        let threads = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (t, th, s, target) = (trace.clone(), threads.clone(), stop.clone(), real.clone());
        std::thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((client, _)) => {
                        client.set_nonblocking(false).expect("a blocking stream");
                        let daemon = UnixStream::connect(&target).expect("reach the daemon");
                        let index = {
                            let mut trace = t.lock().unwrap();
                            trace.push(Vec::new());
                            trace.len() - 1
                        };
                        upstream(
                            client.try_clone().unwrap(),
                            daemon.try_clone().unwrap(),
                            Recorders {
                                trace: t.clone(),
                                threads: th.clone(),
                                peer: peer_pid(&client),
                            },
                            index,
                            old_daemon,
                        );
                        downstream(daemon, client);
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(1)),
                }
            }
        });
        Proxy {
            trace,
            threads,
            stop,
            listen,
            real,
        }
    }

    /// Run `args` against the daemon through the proxy and answer the output
    /// with what every connection it opened sent.
    fn run(&self, daemon: &DaemonFixture, args: &[&str]) -> (Output, Trace) {
        self.trace.lock().unwrap().clear();
        self.threads.lock().unwrap().clear();
        let out = daemon.mp_routed(args);
        // The pumps finish forwarding after the client exits.
        std::thread::sleep(Duration::from_millis(50));
        (out, self.trace.lock().unwrap().clone())
    }

    /// The client's thread count at each connection's first request, for the
    /// last [`Proxy::run`].
    fn threads(&self) -> Vec<usize> {
        self.threads.lock().unwrap().clone()
    }
}

/// Where one connection's pump records what it saw.
struct Recorders {
    trace: Arc<Mutex<Trace>>,
    threads: Arc<Mutex<Vec<usize>>>,
    /// The client process, from the socket's peer credentials.
    peer: libc::pid_t,
}

/// The pid of the process at the other end of a Unix stream.
fn peer_pid(stream: &UnixStream) -> libc::pid_t {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` outlive the call, and `len` is `cred`'s size.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast(),
            &raw mut len,
        )
    };
    assert_eq!(rc, 0, "read the client's peer credentials");
    cred.pid
}

/// The `Threads:` line of a live process's `/proc` status.
fn thread_count(pid: libc::pid_t) -> usize {
    let status =
        std::fs::read_to_string(format!("/proc/{pid}/status")).expect("the client's status");
    status
        .lines()
        .find_map(|line| line.strip_prefix("Threads:"))
        .and_then(|n| n.trim().parse().ok())
        .expect("a Threads: line")
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::fs::remove_file(&self.listen);
        let _ = std::fs::rename(&self.real, &self.listen);
    }
}

/// Forward the client's request lines, recording each one's method.
fn upstream(
    client: UnixStream,
    mut daemon: UnixStream,
    record: Recorders,
    index: usize,
    old_daemon: bool,
) {
    std::thread::spawn(move || {
        let mut lines = BufReader::new(client);
        let mut line = String::new();
        let mut first = true;
        while matches!(lines.read_line(&mut line), Ok(n) if n > 0) {
            // The client is blocked on this request's answer, so it is alive
            // and has started every thread it starts before talking.
            if std::mem::take(&mut first) {
                let count = thread_count(record.peer);
                record.threads.lock().unwrap().push(count);
            }
            let mut request: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            let method = request["method"].as_str().unwrap_or("?").to_string();
            if old_daemon && method == "mailbox.list" {
                if let Some(params) = request.get_mut("params").and_then(Value::as_object_mut) {
                    params.retain(|key, _| key == "account" || key == "ignored");
                }
                line = format!("{request}\n");
            }
            record.trace.lock().unwrap()[index].push(method);
            if daemon.write_all(line.as_bytes()).is_err() {
                break;
            }
            line.clear();
        }
        let _ = daemon.shutdown(std::net::Shutdown::Write);
    });
}

/// Copy the daemon's answers back unchanged.
fn downstream(mut daemon: UnixStream, mut client: UnixStream) {
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = match daemon.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if client.write_all(&buf[..n]).is_err() {
                break;
            }
        }
        let _ = client.shutdown(std::net::Shutdown::Both);
    });
}

/// A seeded root and a daemon over it; the daemon dies before the directory.
struct Root {
    daemon: DaemonFixture,
    _tmp: TempDir,
}

fn start() -> Root {
    let tmp = TempDir::new().expect("a temporary root");
    fixture::seed(tmp.path());
    let daemon = DaemonFixture::start(tmp.path());
    Root { daemon, _tmp: tmp }
}

fn methods(trace: &[&[&str]]) -> Trace {
    trace
        .iter()
        .map(|connection| connection.iter().map(|m| m.to_string()).collect())
        .collect()
}

/// The handshake, then one request that answers the whole listing: the
/// mailboxes it covers, their labels and totals, and their rows.
#[test]
fn a_listing_is_one_request_after_the_handshake() {
    let root = start();
    let proxy = Proxy::start(root.daemon.root(), false);
    for args in [
        &["list-messages", "--mailbox", "sent"][..],
        &["list-messages", "--mailbox", "Team/Reports", "--json"],
        &["list-messages"],
        &["list-messages", "--json", "-n", "1"],
        &["list-messages", "-n", "0"],
    ] {
        let (out, trace) = proxy.run(&root.daemon, args);
        assert!(out.status.success(), "mp {args:?}: {out:?}");
        assert_eq!(
            trace,
            methods(&[&["initialize", "mailbox.list"]]),
            "mp {args:?}"
        );
    }
}

/// An unknown mailbox is refused in that one request too, in the words the
/// client used to print from its own selection.
#[test]
fn an_unknown_mailbox_is_refused_in_the_same_request() {
    let root = start();
    let proxy = Proxy::start(root.daemon.root(), false);
    let (out, trace) = proxy.run(&root.daemon, &["list-messages", "--mailbox", "nope"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.ends_with(
            "Error: 'nope' is not a mailbox of alpha (known: inbox, sent, archive, Team/Reports)\n"
        ),
        "{stderr}"
    );
    assert_eq!(trace, methods(&[&["initialize", "mailbox.list"]]));
}

/// A daemon that predates the listing parameters answers `mailbox.list` with
/// the bare rows; the client then lists each mailbox itself, as it always
/// did, and prints the same bytes.
#[test]
fn a_listing_against_an_older_daemon_prints_the_same_bytes() {
    let root = start();
    let cases: [(&[&str], &[&str]); 3] = [
        (
            &["list-messages", "--mailbox", "sent"],
            &["initialize", "mailbox.list", "message.list"],
        ),
        (
            &["list-messages", "--json"],
            &[
                "initialize",
                "mailbox.list",
                "message.list",
                "message.list",
                "message.list",
                "message.list",
            ],
        ),
        (
            &["list-messages", "--mailbox", "nope"],
            &["initialize", "mailbox.list"],
        ),
    ];
    for (args, expected) in cases {
        let current = {
            let proxy = Proxy::start(root.daemon.root(), false);
            proxy.run(&root.daemon, args).0
        };
        let proxy = Proxy::start(root.daemon.root(), true);
        let (older, trace) = proxy.run(&root.daemon, args);
        drop(proxy);
        assert_byte_identical(&current, &older);
        assert_eq!(trace, methods(&[expected]), "mp {args:?}");
    }
}

/// `mp show` of a stored message and `mp search --local` are the handshake
/// and the one read.
#[test]
fn a_show_and_a_local_search_are_one_request_after_the_handshake() {
    let root = start();
    let proxy = Proxy::start(root.daemon.root(), false);
    for (args, method) in [
        (&["show", fixture::BERICHT][..], "message.get"),
        (&["search", "--local", "ledger"], "message.search"),
    ] {
        let (out, trace) = proxy.run(&root.daemon, args);
        assert!(out.status.success(), "mp {args:?}: {out:?}");
        assert_eq!(trace, methods(&[&["initialize", method]]), "mp {args:?}");
    }
}

/// A one-shot read is a few requests on one connection, with nothing to run
/// in parallel, so it starts no thread besides its own before it talks to the
/// daemon: no runtime worker per core.
#[test]
fn a_one_shot_read_starts_no_thread_before_its_first_request() {
    let root = start();
    let proxy = Proxy::start(root.daemon.root(), false);
    for args in [
        &["list-messages", "--mailbox", "sent"][..],
        &["show", fixture::BERICHT],
        &["search", "--local", "ledger"],
        &["list"],
        &["notes", "list"],
        &["calendar", "list"],
        &["blocked"],
    ] {
        let (out, _) = proxy.run(&root.daemon, args);
        assert!(out.status.success(), "mp {args:?}: {out:?}");
        assert_eq!(proxy.threads(), [1], "mp {args:?}");
    }
}

/// `mp --version` and `mp --help` never reach the daemon.
#[test]
fn the_version_and_the_help_open_no_connection() {
    let root = start();
    let proxy = Proxy::start(root.daemon.root(), false);
    for args in [&["--version"][..], &["--help"]] {
        let (out, trace) = proxy.run(&root.daemon, args);
        assert!(out.status.success(), "mp {args:?}: {out:?}");
        assert_eq!(trace, Trace::new(), "mp {args:?}");
    }
}
