//! The performance harness of the optimisation campaign: daemon methods, the
//! CLI and the TUI measured against an isolated daemon on a seeded fixture.
//!
//! `scripts/bench/run.sh` is the entry point: it builds the release `mp` on
//! its own (so no dev-dependency feature reaches the measured binary), builds
//! this example and `mkfixture`, makes the fixtures once, and calls
//! `perfbench run`. What each metric measures is in
//! `docs/baselines/perf-campaign/README.md`.
//!
//! Five subcommands:
//!
//! - `run` copies each fixture to a scratch root, starts `mp daemon run` on it
//!   (never the user's daemon: every path is the copy's), measures, stops it,
//!   and writes one JSON file of `{meta, metrics}`.
//! - `tui` is the in-process TUI driver `run` spawns as a child, so that
//!   `App::new` reads the fixture's configuration from the environment the
//!   way the real TUI does; it prints its metrics as one JSON line.
//! - `ab` starts an old and a new `mp` daemon, each on its own copy of the
//!   fixture, times every case on both in alternating order, and reports the
//!   ratio new/old of each time with a bootstrap interval.
//! - `counts` is the in-process daemon `run` spawns as a child after the
//!   timed passes: built with `test-support`, it counts the store connections
//!   and statement prepares of every daemon method exactly, and prints them
//!   as one JSON line.
//! - `compare` prints two result files side by side, sorted by change.
//!
//! Every client here speaks the wire itself (NDJSON over the Unix socket), so
//! a byte count is the bytes on the socket and a time to first chunk is the
//! arrival of the first `message.rows` frame, not a decoded struct.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Parser)]
#[command(about = "The mailypoppins performance harness (scripts/bench/run.sh)")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Measure every scale and write one result file.
    Run {
        /// The release `mp` under test.
        #[arg(long)]
        mp: PathBuf,
        /// Where the fixtures live, one directory per scale (`5k`, `50k`).
        #[arg(long)]
        fixtures: PathBuf,
        /// Scratch root: each scale's fixture is copied here and run on.
        #[arg(long)]
        work: PathBuf,
        /// The result file to write.
        #[arg(long)]
        out: PathBuf,
        /// The scales to run, by fixture directory name.
        #[arg(long, value_delimiter = ',', default_value = "5k,50k")]
        scales: Vec<String>,
        /// Metric names (`name` or `name@scale`, one per line) whose spread
        /// between baseline runs exceeds 10%: they are flagged `noisy`.
        #[arg(long)]
        noisy: Option<PathBuf>,
    },
    /// The in-process TUI driver (spawned by `run`; reads the fixture
    /// configuration from `MAILYPOPPINS_CONFIG_DIR`/`MAILYPOPPINS_DATA_DIR`).
    Tui {
        /// The daemon socket.
        #[arg(long)]
        socket: PathBuf,
        /// Route the session through a counting proxy and report requests and
        /// bytes per move instead of timings.
        #[arg(long)]
        count: bool,
        /// Moves down.
        #[arg(long, default_value_t = 200)]
        down: usize,
        /// Moves back up.
        #[arg(long, default_value_t = 50)]
        up: usize,
        /// Print every timing sample too, one JSON object line before the
        /// metrics, for `ab` to pair with the other driver's.
        #[arg(long)]
        samples: bool,
    },
    /// Time two `mp` binaries against each other in alternating pairs, each
    /// daemon on its own copy of the fixture, and report the ratio new/old
    /// of every time metric with its interval.
    Ab {
        /// The `mp` before the change.
        #[arg(long)]
        old: PathBuf,
        /// The `mp` after it.
        #[arg(long)]
        new: PathBuf,
        #[arg(long)]
        fixtures: PathBuf,
        #[arg(long)]
        work: PathBuf,
        /// The result file to write.
        #[arg(long)]
        out: PathBuf,
        #[arg(long, value_delimiter = ',', default_value = "5k,50k")]
        scales: Vec<String>,
        /// A `perfbench` built from the old tree (`scripts/bench/build-old.sh`),
        /// whose TUI driver runs the old TUI against the old daemon while this
        /// one runs the new: with it the TUI's times are paired too.
        #[arg(long)]
        old_tui: Option<PathBuf>,
    },
    /// The in-process counting daemon (spawned by `run`): every daemon method
    /// once more, with the store connections it opened and the statements it
    /// prepared counted exactly, then parallel rounds and the store
    /// descriptors they leave; prints its metrics as one JSON line.
    Counts,
    /// Compare two result files: before, after and the change, sorted by it.
    Compare {
        before: PathBuf,
        after: PathBuf,
        /// The change in percent past which a metric is reported as moved.
        #[arg(long, default_value_t = 10.0)]
        threshold: f64,
        /// The current noisy list, applied on top of the flags each file
        /// was written with.
        #[arg(long)]
        noisy: Option<PathBuf>,
    },
}

fn main() -> Result<()> {
    // An example builds with `test-support`, whose resolvers would answer with
    // a per-process sandbox; the harness gives every process its own `HOME`
    // and directories under the fixture root instead (PERSO-410).
    mailypoppins::config::use_real_directories();
    match Cli::parse().cmd {
        Cmd::Run {
            mp,
            fixtures,
            work,
            out,
            scales,
            noisy,
        } => run(&mp, &fixtures, &work, &out, &scales, noisy.as_deref()),
        Cmd::Tui {
            socket,
            count,
            down,
            up,
            samples,
        } => tui::main(&socket, count, down, up, samples),
        Cmd::Ab {
            old,
            new,
            fixtures,
            work,
            out,
            scales,
            old_tui,
        } => ab(
            &old,
            &new,
            &fixtures,
            &work,
            &out,
            &scales,
            old_tui.as_deref(),
        ),
        Cmd::Counts => counts::main(),
        Cmd::Compare {
            before,
            after,
            threshold,
            noisy,
        } => compare(&before, &after, threshold, noisy.as_deref()),
    }
}

// ---------------------------------------------------------------------------
// Metrics
// ---------------------------------------------------------------------------

/// One metric of a result file: a distribution (`p50`, `p95`, `n`) or a
/// single `value`.
#[derive(Serialize, Deserialize, Clone, Debug)]
struct Metric {
    name: String,
    scale: String,
    unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    p50: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    p95: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    n: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    value: Option<f64>,
    /// Set when the baseline runs showed this metric's p50 moving by more
    /// than 10% with the code unchanged (`scripts/bench/noisy.txt`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    noisy: bool,
}

impl Metric {
    /// The headline number: the p50 of a distribution, else the value.
    fn headline(&self) -> Option<f64> {
        self.p50.or(self.value)
    }
}

/// The percentile `p` (0..=100) of `samples` by nearest rank.
fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

/// A distribution metric over `samples`, rounded to a precision that keeps
/// the file readable.
fn dist(name: &str, scale: &str, unit: &str, samples: &[f64]) -> Metric {
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    Metric {
        name: name.to_string(),
        scale: scale.to_string(),
        unit: unit.to_string(),
        p50: Some(round(percentile(&sorted, 50.0))),
        p95: Some(round(percentile(&sorted, 95.0))),
        n: Some(samples.len()),
        value: None,
        noisy: false,
    }
}

/// A single-value metric.
fn value(name: &str, scale: &str, unit: &str, v: f64) -> Metric {
    Metric {
        name: name.to_string(),
        scale: scale.to_string(),
        unit: unit.to_string(),
        p50: None,
        p95: None,
        n: None,
        value: Some(round(v)),
        noisy: false,
    }
}

/// Four significant decimals for milliseconds, whole numbers left whole.
fn round(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

// CPU time beside every wall time: on a shared machine the wall time of a call
// moves with the load of its neighbours, the CPU it burns much less.

/// The daemon under measurement, whose CPU clock the metrics read; the TUI
/// child learns it from `PERFBENCH_DAEMON_PID`.
static DAEMON_PID: AtomicU32 = AtomicU32::new(0);

fn clock_ms(clock: libc::clockid_t) -> Result<f64> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec.
    if unsafe { libc::clock_gettime(clock, &mut ts) } != 0 {
        bail!("clock_gettime: {}", std::io::Error::last_os_error());
    }
    Ok(ts.tv_sec as f64 * 1000.0 + ts.tv_nsec as f64 / 1e6)
}

/// The calibration metrics: how long this machine took, on the thread CPU
/// clock, for a fixed workload sampled among the runs of one phase, named
/// after the first segment of that phase's metrics (`machine.calib.daemon`
/// goes with `daemon.*`).
const CALIB: &str = "machine.calib.";

/// `reps` runs of a fixed single-thread workload shaped like the daemon's own
/// (a random walk over 4 MiB, then JSON encoding and decoding of 2 000 rows),
/// in thread CPU ms. The CPU clock still stretches when the shared machine
/// lowers its clock or loads the other hyperthread of a core; `compare`
/// warns when this moved between two runs, since their times then differ for
/// reasons outside the code.
fn calibrate(samples: &mut Vec<f64>, reps: usize) -> Result<()> {
    for _ in 0..reps {
        let cpu0 = clock_ms(libc::CLOCK_THREAD_CPUTIME_ID)?;
        let mut table = vec![0u64; 1 << 19];
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..400_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let i = (x as usize) & (table.len() - 1);
            table[i] = table[i].wrapping_add(x);
        }
        let rows: Vec<Value> = (0..2_000)
            .map(|i| {
                json!({
                    "id": format!("Bulk/{i}"),
                    "subject": format!("calibration row {i} for the east core pour"),
                    "from": "Calibration <calib@fixture.invalid>",
                    "flags": ["seen"],
                    "size": table[i],
                })
            })
            .collect();
        let text = serde_json::to_vec(&rows)?;
        let back: Vec<Value> = serde_json::from_slice(&text)?;
        std::hint::black_box(back);
        samples.push(clock_ms(libc::CLOCK_THREAD_CPUTIME_ID)? - cpu0);
    }
    Ok(())
}

/// CPU time the daemon has used, every thread and exited ones included, in
/// ms: its process CPU clock, exact to the nanosecond.
fn daemon_cpu_ms() -> Result<f64> {
    let pid = DAEMON_PID.load(Ordering::SeqCst);
    let mut clock: libc::clockid_t = 0;
    // SAFETY: `clock` is a valid, writable clockid_t.
    let rc = unsafe { libc::clock_getcpuclockid(pid as libc::pid_t, &mut clock) };
    if pid == 0 || rc != 0 {
        bail!("no CPU clock for the daemon (pid {pid}, error {rc})");
    }
    clock_ms(clock)
}

/// CPU time of this process's children that have been waited for, in ms.
fn children_cpu_ms() -> f64 {
    // SAFETY: an all-zero rusage is valid, and `usage` is writable.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: as above; RUSAGE_CHILDREN is a valid target.
    unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut usage) };
    let tv = |t: libc::timeval| t.tv_sec as f64 * 1000.0 + t.tv_usec as f64 / 1000.0;
    tv(usage.ru_utime) + tv(usage.ru_stime)
}

/// `scripts/bench/noisy.txt`: one `name` or `name@scale` per line, where
/// `name` may hold one `*` (`*.latency`, `cold_start.*`); `#` comments allowed.
fn read_noisy(path: Option<&Path>) -> Result<Vec<String>> {
    let Some(path) = path else {
        return Ok(Vec::new());
    };
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(text
        .lines()
        .map(|l| l.split('#').next().unwrap_or("").trim().to_string())
        .filter(|l| !l.is_empty())
        .collect())
}

fn is_noisy(noisy: &[String], m: &Metric) -> bool {
    let name_matches = |pat: &str| match pat.split_once('*') {
        Some((pre, suf)) => {
            m.name.len() >= pre.len() + suf.len()
                && m.name.starts_with(pre)
                && m.name.ends_with(suf)
        }
        None => pat == m.name,
    };
    noisy.iter().any(|n| match n.split_once('@') {
        Some((pat, scale)) => scale == m.scale && name_matches(pat),
        None => name_matches(n),
    })
}

// ---------------------------------------------------------------------------
// The wire client
// ---------------------------------------------------------------------------

/// A raw NDJSON connection to the daemon, counting what crosses the socket.
struct Wire {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next_id: u64,
}

/// One answered request: its result, its timing and its bytes.
struct Answer {
    result: Result<Value, Value>,
    elapsed: Duration,
    req_bytes: usize,
    resp_bytes: usize,
}

/// One streamed listing: the answer, the first chunk and the last row.
struct Streamed {
    elapsed: Duration,
    ttfc: Option<Duration>,
    req_bytes: usize,
    resp_bytes: usize,
    rows: u64,
}

/// The identity an isolated client presents: the fixture copy's own paths,
/// spelt as the daemon was started with them.
#[derive(Clone)]
struct Paths {
    root: PathBuf,
    data: PathBuf,
    config: PathBuf,
}

impl Paths {
    fn of(root: &Path) -> Paths {
        Paths {
            root: root.to_path_buf(),
            data: root.join("data"),
            config: root.join("config"),
        }
    }

    fn socket(&self) -> PathBuf {
        self.data.join("runtime").join("daemon.sock")
    }

    /// The environment that points `mp` at this copy and nowhere else.
    fn env(&self, cmd: &mut Command) {
        cmd.env("HOME", &self.root)
            .env("MAILYPOPPINS_CONFIG_DIR", &self.config)
            .env("MAILYPOPPINS_DATA_DIR", &self.data)
            .env("MAILYPOPPINS_DAEMON_AUTOSTART", "0")
            .env("MAILYPOPPINS_DAEMON_IDLE_EXIT_MS", "3600000")
            .env_remove("MAILYPOPPINS_PROFILE")
            .env_remove("RUST_LOG");
    }
}

impl Wire {
    /// Connect and run the `initialize` handshake as a TUI would.
    fn open(socket: &Path, paths: &Paths) -> Result<Wire> {
        let stream = UnixStream::connect(socket)
            .with_context(|| format!("connecting to {}", socket.display()))?;
        stream.set_read_timeout(Some(Duration::from_secs(120)))?;
        let mut wire = Wire {
            reader: BufReader::with_capacity(1 << 20, stream.try_clone()?),
            writer: stream,
            next_id: 1,
        };
        let hello = wire.call(
            "initialize",
            json!({
                "client": {"type": "tui", "version": env!("CARGO_PKG_VERSION")},
                "protocol": {"min": 1, "max": 1},
                "capabilities": {
                    "required": ["message.list_stream", "message.list_conversations"],
                    "optional": [],
                },
                "identity": {
                    "data_dir": paths.data.to_string_lossy(),
                    "config_dir": paths.config.to_string_lossy(),
                },
            }),
        )?;
        if let Err(e) = hello.result {
            bail!("initialize refused: {e}");
        }
        Ok(wire)
    }

    fn send(&mut self, method: &str, params: Value) -> Result<(u64, usize)> {
        let id = self.next_id;
        self.next_id += 1;
        let mut line = serde_json::to_vec(&json!({
            "jsonrpc": "2.0", "id": id, "method": method, "params": params,
        }))?;
        line.push(b'\n');
        self.writer.write_all(&line)?;
        Ok((id, line.len()))
    }

    /// One line off the socket, its byte count included.
    fn line(&mut self, buf: &mut Vec<u8>) -> Result<usize> {
        buf.clear();
        let n = self.reader.read_until(b'\n', buf)?;
        if n == 0 {
            bail!("the daemon closed the connection");
        }
        Ok(n)
    }

    /// A request and its answer. Notifications that arrive in between (the
    /// event stream of a bootstrapped connection) are skipped and not counted.
    fn call(&mut self, method: &str, params: Value) -> Result<Answer> {
        let began = Instant::now();
        let (id, req_bytes) = self.send(method, params)?;
        let mut buf = Vec::new();
        loop {
            let n = self.line(&mut buf)?;
            let elapsed = began.elapsed();
            let frame: Value = serde_json::from_slice(&buf)?;
            if frame.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            let result = match frame.get("error") {
                Some(e) => Err(e.clone()),
                None => Ok(frame.get("result").cloned().unwrap_or(Value::Null)),
            };
            return Ok(Answer {
                result,
                elapsed,
                req_bytes,
                resp_bytes: n,
            });
        }
    }

    /// Every `state.event` that arrives until the connection has been quiet
    /// for `quiet`: their bytes and their count by kind.
    fn events_until_quiet(&mut self, quiet: Duration) -> Result<(u64, BTreeMap<String, u64>)> {
        self.writer.set_read_timeout(Some(quiet))?;
        let (mut bytes, mut kinds) = (0, BTreeMap::new());
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match self.reader.read_until(b'\n', &mut buf) {
                Ok(0) => bail!("the daemon closed the connection"),
                Ok(n) => {
                    let frame: Value = serde_json::from_slice(&buf)?;
                    if frame["method"] == "state.event" {
                        bytes += n as u64;
                        let kind = frame["params"]["kind"].as_str().unwrap_or("?");
                        *kinds.entry(kind.to_string()).or_insert(0) += 1;
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    break
                }
                Err(e) => return Err(e.into()),
            }
        }
        self.writer
            .set_read_timeout(Some(Duration::from_secs(120)))?;
        Ok((bytes, kinds))
    }

    /// A streamed listing (`message.list_stream`, `message.list_conversations`):
    /// done once the answer has come and the chunks hold `total` rows.
    fn stream(&mut self, method: &str, chunk: &str, params: Value) -> Result<Streamed> {
        #[derive(Deserialize)]
        struct Frame {
            id: Option<u64>,
            method: Option<String>,
            params: Option<ChunkParams>,
            result: Option<Started>,
            error: Option<Value>,
        }
        #[derive(Deserialize)]
        struct ChunkParams {
            rows: Option<Vec<serde::de::IgnoredAny>>,
        }
        #[derive(Deserialize)]
        struct Started {
            total: u64,
        }
        let began = Instant::now();
        let (id, req_bytes) = self.send(method, params)?;
        let mut buf = Vec::new();
        let (mut ttfc, mut total, mut rows, mut resp_bytes) = (None, None, 0u64, 0usize);
        loop {
            let n = self.line(&mut buf)?;
            let at = began.elapsed();
            let frame: Frame = serde_json::from_slice(&buf)?;
            if frame.id == Some(id) {
                if let Some(e) = frame.error {
                    bail!("{method} refused: {e}");
                }
                total = Some(frame.result.map(|s| s.total).unwrap_or(0));
                resp_bytes += n;
            } else if frame.method.as_deref() == Some(chunk) {
                ttfc.get_or_insert(at);
                rows += frame
                    .params
                    .and_then(|p| p.rows)
                    .map(|r| r.len() as u64)
                    .unwrap_or(0);
                resp_bytes += n;
            }
            if total.is_some_and(|t| rows >= t) {
                return Ok(Streamed {
                    elapsed: at,
                    ttfc,
                    req_bytes,
                    resp_bytes,
                    rows,
                });
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The isolated daemon
// ---------------------------------------------------------------------------

/// A `mp daemon run` child on one fixture copy.
struct Daemon {
    child: Child,
    paths: Paths,
}

impl Daemon {
    /// Spawn the daemon; it is not answering yet.
    fn spawn(mp: &Path, paths: &Paths) -> Result<Daemon> {
        let _ = std::fs::remove_file(paths.socket());
        let mut cmd = Command::new(mp);
        cmd.args(["daemon", "run"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        paths.env(&mut cmd);
        let child = cmd
            .spawn()
            .with_context(|| format!("spawning {}", mp.display()))?;
        Ok(Daemon {
            child,
            paths: paths.clone(),
        })
    }

    /// The first handshake the daemon answers, retried every millisecond.
    fn handshake(&mut self, budget: Duration) -> Result<Wire> {
        let began = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait()? {
                bail!("the daemon exited at start: {status}");
            }
            match Wire::open(&self.paths.socket(), &self.paths) {
                Ok(wire) => return Ok(wire),
                Err(e) if began.elapsed() > budget => return Err(e.context("daemon start")),
                Err(_) => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    /// The daemon's peak resident set so far, in MiB (`VmHWM`).
    fn peak_rss_mib(&self) -> Result<f64> {
        let status = std::fs::read_to_string(format!("/proc/{}/status", self.child.id()))?;
        let kib: f64 = status
            .lines()
            .find_map(|l| l.strip_prefix("VmHWM:"))
            .and_then(|v| v.split_whitespace().next())
            .and_then(|v| v.parse().ok())
            .ok_or_else(|| anyhow!("no VmHWM in /proc status"))?;
        Ok(kib / 1024.0)
    }

    /// `daemon.stop` with no grace, then wait for the exit (a kill past 20 s).
    fn stop(mut self) -> Result<()> {
        if let Ok(mut wire) = Wire::open(&self.paths.socket(), &self.paths) {
            let _ = wire.call("daemon.stop", json!({"grace_secs": 0}));
        }
        let began = Instant::now();
        while self.child.try_wait()?.is_none() {
            if began.elapsed() > Duration::from_secs(20) {
                let _ = self.child.kill();
                let _ = self.child.wait();
                bail!("the daemon did not stop within 20 s and was killed");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Answer `method` until it succeeds (an account the daemon is still opening
/// refuses for a moment), up to `budget`.
fn until_ok(wire: &mut Wire, method: &str, params: &Value, budget: Duration) -> Result<Answer> {
    let began = Instant::now();
    loop {
        let answer = wire.call(method, params.clone())?;
        match &answer.result {
            Ok(_) => return Ok(answer),
            Err(e) if began.elapsed() > budget => bail!("{method} kept failing: {e}"),
            Err(_) => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

// ---------------------------------------------------------------------------
// The counting proxy
// ---------------------------------------------------------------------------

/// Requests and bytes that crossed a [`Proxy`].
#[derive(Default)]
struct Counters {
    /// Lines from a client to the daemon: requests (notifications from a
    /// client are none in this protocol).
    requests: AtomicU64,
    up_bytes: AtomicU64,
    down_bytes: AtomicU64,
    connections: AtomicU64,
}

impl Counters {
    fn snapshot(&self) -> (u64, u64, u64) {
        (
            self.requests.load(Ordering::SeqCst),
            self.up_bytes.load(Ordering::SeqCst) + self.down_bytes.load(Ordering::SeqCst),
            self.connections.load(Ordering::SeqCst),
        )
    }
}

/// A Unix-socket proxy in front of the daemon that counts what crosses it,
/// so a client's round trips are counted without touching the client.
struct Proxy {
    counters: Arc<Counters>,
    stop: Arc<AtomicBool>,
    listen: PathBuf,
}

impl Proxy {
    fn start(listen: &Path, target: &Path) -> Result<Proxy> {
        let _ = std::fs::remove_file(listen);
        let listener = UnixListener::bind(listen)?;
        listener.set_nonblocking(true)?;
        let counters = Arc::new(Counters::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (c, s, target) = (counters.clone(), stop.clone(), target.to_path_buf());
        std::thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((client, _)) => {
                        let _ = client.set_nonblocking(false);
                        let Ok(daemon) = UnixStream::connect(&target) else {
                            continue;
                        };
                        c.connections.fetch_add(1, Ordering::SeqCst);
                        pump(
                            client.try_clone().unwrap(),
                            daemon.try_clone().unwrap(),
                            c.clone(),
                            true,
                        );
                        pump(daemon, client, c.clone(), false);
                    }
                    Err(_) => std::thread::sleep(Duration::from_micros(200)),
                }
            }
        });
        Ok(Proxy {
            counters,
            stop,
            listen: listen.to_path_buf(),
        })
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::fs::remove_file(&self.listen);
    }
}

/// Copy `from` to `to` on a thread, counting bytes (and newlines, upstream).
fn pump(mut from: UnixStream, mut to: UnixStream, c: Arc<Counters>, upstream: bool) {
    std::thread::spawn(move || {
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let n = match from.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            if upstream {
                c.up_bytes.fetch_add(n as u64, Ordering::SeqCst);
                let lines = buf[..n].iter().filter(|b| **b == b'\n').count();
                c.requests.fetch_add(lines as u64, Ordering::SeqCst);
            } else {
                c.down_bytes.fetch_add(n as u64, Ordering::SeqCst);
            }
            if to.write_all(&buf[..n]).is_err() {
                break;
            }
        }
        let _ = to.shutdown(std::net::Shutdown::Both);
    });
}

// ---------------------------------------------------------------------------
// The run
// ---------------------------------------------------------------------------

/// Warm runs of a fast call; a slow one (warm-up over [`SLOW_MS`]) gets as
/// many as [`SLOW_BUDGET_MS`] allows, never fewer than [`MIN_SLOW_RUNS`].
const WARM_RUNS: usize = 50;
const SLOW_MS: f64 = 100.0;
const SLOW_BUDGET_MS: f64 = 4000.0;
const MIN_SLOW_RUNS: usize = 10;

/// How many warm runs a call whose warm-up took `warm_ms` gets.
fn runs_for(warm_ms: f64) -> usize {
    if warm_ms <= SLOW_MS {
        WARM_RUNS
    } else {
        ((SLOW_BUDGET_MS / warm_ms) as usize).clamp(MIN_SLOW_RUNS, WARM_RUNS)
    }
}

fn run(
    mp: &Path,
    fixtures: &Path,
    work: &Path,
    out: &Path,
    scales: &[String],
    noisy: Option<&Path>,
) -> Result<()> {
    let noisy = read_noisy(noisy)?;
    let began = Instant::now();
    let load_before = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
    let mut metrics = Vec::new();
    for scale in scales {
        let source = fixtures.join(scale);
        if !source.join("config").join("config.toml").exists() {
            bail!(
                "no fixture at {} (scripts/bench/run.sh makes it)",
                source.display()
            );
        }
        let phase = |label: &str| {
            let at = began.elapsed().as_secs_f64();
            eprintln!("[perfbench] {at:>6.1}s {scale}: {label}");
        };
        let calibrated =
            |of: &str, samples: &[f64]| dist(&format!("{CALIB}{of}"), scale, "ms", samples);
        phase("mirror the fixture");
        let paths = prepare(&source, &work.join(scale))?;
        phase("cold start");
        let mut calib = Vec::new();
        cold_start(mp, &paths, scale, &mut metrics, &mut calib)?;
        metrics.push(calibrated("cold_start", &calib));

        let (daemon, mut wire) = start(mp, &paths)?;
        DAEMON_PID.store(daemon.child.id(), Ordering::SeqCst);
        phase("daemon methods");
        let mut calib = Vec::new();
        methods(&mut wire, scale, &mut metrics, &mut calib)?;
        metrics.push(calibrated("daemon", &calib));
        phase("cli");
        let mut calib = Vec::new();
        cli(mp, &paths, scale, &mut metrics, &mut calib)?;
        metrics.push(calibrated("cli", &calib));
        phase("tui");
        tui_pass(&paths, scale, false, &mut metrics)?;
        tui_pass(&paths, scale, true, &mut metrics)?;
        phase("reads under a writer");
        let mut calib = Vec::new();
        writer(&mut wire, &paths, scale, &mut metrics, &mut calib)?;
        metrics.push(calibrated("writer", &calib));
        metrics.push(value(
            "daemon.peak_rss",
            scale,
            "MiB",
            daemon.peak_rss_mib()?,
        ));
        drop(wire);
        daemon.stop()?;
        phase("store work counts");
        counts_pass(&paths, scale, &mut metrics)?;
        phase("done");
    }
    for m in &mut metrics {
        m.noisy = is_noisy(&noisy, m);
    }
    let sh = |args: &[&str]| -> String {
        Command::new(args[0])
            .args(&args[1..])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    };
    let cpu = std::fs::read_to_string("/proc/cpuinfo")
        .unwrap_or_default()
        .lines()
        .find_map(|l| {
            l.strip_prefix("model name")
                .map(|v| v.trim_start_matches([' ', '\t', ':']).to_string())
        })
        .unwrap_or_default();
    let meta = json!({
        "timestamp": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "git": sh(&["git", "rev-parse", "--short", "HEAD"]),
        "git_dirty": !sh(&["git", "status", "--porcelain", "--untracked-files=no"]).is_empty(),
        "host": sh(&["hostname"]),
        "kernel": sh(&["uname", "-r"]),
        "cpu": cpu,
        "cpus": std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0),
        "loadavg_before": load_before.trim(),
        "loadavg_after": std::fs::read_to_string("/proc/loadavg").unwrap_or_default().trim(),
        "duration_s": round(began.elapsed().as_secs_f64()),
        "scales": scales,
    });
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(
        out,
        serde_json::to_vec_pretty(&json!({"meta": meta, "metrics": metrics}))?,
    )?;
    eprintln!("[perfbench] {} metrics in {}", metrics.len(), out.display());
    Ok(())
}

/// Mirror the fixture at `source` to the work root `root` and return its
/// paths. The blob links are made once per fixture: walking the 50k
/// fixture's 66k blob files to check them took minutes whenever other jobs
/// had pushed their inodes out of the cache.
fn prepare(source: &Path, root: &Path) -> Result<Paths> {
    let linked = root.with_extension("linked");
    let stamp = std::fs::read(source.join(".stamp")).ok();
    let relink = stamp.is_none() || std::fs::read(&linked).ok() != stamp;
    if relink {
        let _ = std::fs::remove_file(&linked);
    }
    mirror_fixture(source, root, false, relink)
        .with_context(|| format!("mirroring {}", source.display()))?;
    if let (true, Some(stamp)) = (relink, &stamp) {
        std::fs::write(&linked, stamp)?;
    }
    Ok(Paths::of(root))
}

/// A daemon on `paths`, answering, with both accounts open.
fn start(mp: &Path, paths: &Paths) -> Result<(Daemon, Wire)> {
    let mut daemon = Daemon::spawn(mp, paths)?;
    let mut wire = daemon.handshake(Duration::from_secs(60))?;
    for account in ["alpha", "beta"] {
        until_ok(
            &mut wire,
            "mailbox.list",
            &json!({"account": account}),
            OPEN_LIMIT,
        )?;
    }
    Ok((daemon, wire))
}

/// Make the work root a mirror of the fixture. Every file under a `blobs`
/// directory is a hard link to the fixture's own: a blob is
/// content-addressed, written by a rename and removed by an unlink, never
/// changed in place, so the fixture stays intact. The `blobs` directories are
/// walked only when `link_blobs` is set, once per fixture, and otherwise left
/// as the last run left them: the blobs a run's writer added are then
/// unreferenced by the restored store, so no read meets them, and the next
/// run's writer writes the same ones again. Every other file (the stores and
/// the config, which a run writes) is synced to the fixture's bytes, and
/// whatever else the last run added outside `blobs` is removed.
fn mirror_fixture(from: &Path, to: &Path, in_blobs: bool, link_blobs: bool) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    std::fs::create_dir_all(to)?;
    std::fs::set_permissions(to, std::fs::metadata(from)?.permissions())?;
    let mut stale = std::collections::HashSet::new();
    for entry in std::fs::read_dir(to)? {
        stale.insert(entry?.file_name());
    }
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        stale.remove(&entry.file_name());
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        let kind = entry.file_type()?;
        let blobs = in_blobs || entry.file_name() == "blobs";
        if kind.is_dir() && blobs && !link_blobs && dst.is_dir() {
            continue;
        } else if kind.is_dir() {
            mirror_fixture(&src, &dst, blobs, link_blobs)?;
        } else if kind.is_file() && in_blobs {
            match std::fs::symlink_metadata(&dst) {
                Ok(have) if have.ino() == entry.metadata()?.ino() => continue,
                Ok(_) => std::fs::remove_file(&dst)?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
            std::fs::hard_link(&src, &dst)?;
        } else if kind.is_file() {
            sync_file(&src, &dst)?;
        } else {
            bail!("{} is neither a file nor a directory", src.display());
        }
    }
    for name in stale {
        let path = to.join(name);
        if std::fs::symlink_metadata(&path)?.is_dir() {
            std::fs::remove_dir_all(&path)?;
        } else {
            std::fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// Make `dst` byte for byte equal to `src`, rewriting only the 1 MiB chunks
/// that differ: a run changes a few MiB of the 50k fixture's 223 MiB store,
/// and a whole copy of it waited minutes on write-back when other jobs were
/// loading the disk.
fn sync_file(src: &Path, dst: &Path) -> Result<()> {
    use std::os::unix::fs::FileExt;
    if !std::fs::symlink_metadata(dst).is_ok_and(|m| m.is_file()) {
        let _ = std::fs::remove_dir_all(dst);
        std::fs::copy(src, dst)?;
        return Ok(());
    }
    let from = std::fs::File::open(src)?;
    let to = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(dst)?;
    let len = from.metadata()?.len();
    to.set_len(len)?;
    const CHUNK: u64 = 1 << 20;
    let (mut want, mut have) = (vec![0u8; CHUNK as usize], vec![0u8; CHUNK as usize]);
    let mut at = 0;
    while at < len {
        let n = CHUNK.min(len - at) as usize;
        from.read_exact_at(&mut want[..n], at)?;
        to.read_exact_at(&mut have[..n], at)?;
        if want[..n] != have[..n] {
            to.write_all_at(&want[..n], at)?;
        }
        at += n as u64;
    }
    Ok(())
}

/// How long a fresh daemon may take to open a store: its first open runs
/// `PRAGMA integrity_check` over the whole file, about 2 s for the 50k store
/// on an idle machine but over 120 s when other jobs held every CPU.
const OPEN_LIMIT: Duration = Duration::from_secs(600);

/// Spawn to the first answered handshake, and to the first answered listing
/// of the big mailbox, six times over with the first discarded; the page
/// cache stays warm, so this is the process and the store open, not the disk.
fn cold_start(
    mp: &Path,
    paths: &Paths,
    scale: &str,
    metrics: &mut Vec<Metric>,
    calib: &mut Vec<f64>,
) -> Result<()> {
    let (mut hello, mut first) = (Vec::new(), Vec::new());
    // The first start after the copy ran 8 s at 5k and 25 s at 50k against
    // under 0.5 s and 2 s for the next ones (fresh copy still being written
    // back, the binary out of the page cache): it is discarded as a warm-up.
    for round in 0..6 {
        calibrate(calib, 3)?;
        let began = Instant::now();
        let mut daemon = Daemon::spawn(mp, paths)?;
        let mut wire = daemon.handshake(Duration::from_secs(60))?;
        let handshake = ms(began.elapsed());
        until_ok(
            &mut wire,
            "message.list",
            &json!({"account": "alpha", "mailbox": "Bulk", "limit": 20}),
            OPEN_LIMIT,
        )?;
        if round > 0 {
            hello.push(handshake);
            first.push(ms(began.elapsed()));
        }
        drop(wire);
        daemon.stop()?;
    }
    metrics.push(dist("cold_start.handshake", scale, "ms", &hello));
    metrics.push(dist("cold_start.first_list", scale, "ms", &first));
    Ok(())
}

/// One daemon method a client calls, plain or streamed, with its samples.
struct Case {
    label: &'static str,
    method: &'static str,
    /// The chunk notification of a streamed listing; `None` for a plain call.
    chunk: Option<&'static str>,
    params: Value,
    runs: usize,
    latency: Vec<f64>,
    cpu: Vec<f64>,
    ttfc: Vec<f64>,
    /// The rows of the last answer: a listing's messages, a search's hits.
    rows: Option<u64>,
    /// The rows the fixture guarantees, checked on every call.
    expect_rows: Option<u64>,
    req_bytes: usize,
    resp_bytes: usize,
    /// Count a refusal as an answer: a read the fixture holds nothing for
    /// (an event, an invitation) still does its store work before refusing.
    tolerant: bool,
    /// The last refusal a tolerant case got.
    refusal: Option<String>,
}

impl Case {
    /// Insist on `rows` rows in every answer, so a fixture or a daemon that
    /// drifted fails the run instead of timing different work.
    fn expecting(mut self, rows: u64) -> Case {
        self.expect_rows = Some(rows);
        self
    }

    /// Take a refusal as the answer; only the count pass calls such a case.
    fn tolerant(mut self) -> Case {
        self.tolerant = true;
        self
    }

    fn check_rows(&self) -> Result<()> {
        match self.expect_rows {
            Some(want) if self.rows != Some(want) => bail!(
                "{}: expected {want} rows, the daemon answered {:?}",
                self.label,
                self.rows
            ),
            _ => Ok(()),
        }
    }

    fn new(
        label: &'static str,
        method: &'static str,
        chunk: Option<&'static str>,
        params: Value,
    ) -> Case {
        Case {
            label,
            method,
            chunk,
            params,
            runs: 0,
            latency: Vec::new(),
            cpu: Vec::new(),
            ttfc: Vec::new(),
            rows: None,
            expect_rows: None,
            req_bytes: 0,
            resp_bytes: 0,
            tolerant: false,
            refusal: None,
        }
    }

    /// One call: its latency and, streamed, its first chunk, in ms; the
    /// bytes and rows of the last call are the ones reported.
    fn hit(&mut self, wire: &mut Wire) -> Result<(f64, Option<f64>)> {
        let Some(chunk) = self.chunk else {
            let answer = wire.call(self.method, self.params.clone())?;
            match &answer.result {
                Err(e) if self.tolerant => self.refusal = Some(e.to_string()),
                Err(e) => bail!("{}: {} refused: {e}", self.label, self.method),
                Ok(_) => {}
            }
            (self.req_bytes, self.resp_bytes) = (answer.req_bytes, answer.resp_bytes);
            if let Ok(result) = &answer.result {
                self.rows = ["messages", "hits", "rows", "ids"]
                    .iter()
                    .find_map(|key| result.get(key)?.as_array())
                    .map(|rows| rows.len() as u64);
            }
            self.check_rows()?;
            return Ok((ms(answer.elapsed), None));
        };
        let streamed = wire.stream(self.method, chunk, self.params.clone())?;
        (self.req_bytes, self.resp_bytes) = (streamed.req_bytes, streamed.resp_bytes);
        self.rows = Some(streamed.rows);
        self.check_rows()?;
        let first = streamed.ttfc.unwrap_or(streamed.elapsed);
        Ok((ms(streamed.elapsed), Some(ms(first))))
    }

    /// Whether this case runs in `round` of `rounds`: its runs spread evenly
    /// over the rounds.
    fn runs_in(&self, round: usize, rounds: usize) -> bool {
        round * self.runs / rounds != (round + 1) * self.runs / rounds
    }

    fn push(self, scale: &str, metrics: &mut Vec<Metric>) {
        let name = |what: &str| format!("daemon.{}.{what}", self.label);
        metrics.push(dist(&name("latency"), scale, "ms", &self.latency));
        metrics.push(dist(&name("cpu"), scale, "ms", &self.cpu));
        if self.chunk.is_some() {
            metrics.push(dist(&name("ttfc"), scale, "ms", &self.ttfc));
        }
        if let Some(rows) = self.rows {
            metrics.push(value(&name("rows"), scale, "rows", rows as f64));
        }
        metrics.push(value(&name("req_bytes"), scale, "B", self.req_bytes as f64));
        metrics.push(value(
            &name("resp_bytes"),
            scale,
            "B",
            self.resp_bytes as f64,
        ));
    }
}

/// The `limit` of a measured search, which the common term always fills.
const SEARCH_LIMIT: u64 = 100;

/// The `Bulk` bodies carrying the rare term, `mkfixture --needles` in
/// `run.sh`, at every scale.
const RARE_HITS: u64 = 10;

/// Every daemon method a client calls, over warm runs. The runs go round
/// robin, each case's spread evenly over the rounds with one calibration
/// sample per round, so a burst of load on the shared machine lands on every
/// metric and on the calibration alike instead of on whichever case was
/// being timed. The fixture's addresses: `Bulk/1` is plain, `Bulk/16`
/// carries HTML (`mkfixture --rich`: every 4th message, but a threaded reply
/// keeps its raw headers instead, so the first HTML row is the thread root
/// uid 16), `inbox/900001` is the 10 MiB body.
fn methods(
    wire: &mut Wire,
    scale: &str,
    metrics: &mut Vec<Metric>,
    calib: &mut Vec<f64>,
) -> Result<()> {
    let mut cases = method_cases();
    for case in &mut cases {
        let (warm, _) = case.hit(wire)?;
        case.runs = runs_for(warm);
    }
    let rounds = cases.iter().map(|c| c.runs).max().unwrap_or(0);
    for round in 0..rounds {
        calibrate(calib, 1)?;
        for case in &mut cases {
            if !case.runs_in(round, rounds) {
                continue;
            }
            let cpu0 = daemon_cpu_ms()?;
            let (took, first) = case.hit(wire)?;
            case.cpu.push(daemon_cpu_ms()? - cpu0);
            case.latency.push(took);
            case.ttfc.extend(first);
        }
    }
    for case in cases {
        case.push(scale, metrics);
    }
    Ok(())
}

/// The daemon methods [`methods`] and the A/B mode time, on the fixture's
/// addresses.
fn method_cases() -> Vec<Case> {
    let a = "alpha";
    let bulk = json!({"account": a, "mailbox": "Bulk"});
    let get = |id: &str, body: bool| json!({"account": a, "id": id, "body": body});
    let search = |query: &str| json!({"account": a, "query": query, "limit": SEARCH_LIMIT});
    let list = |limit: u32| json!({"account": a, "mailbox": "Bulk", "limit": limit});
    vec![
        Case::new("state.bootstrap", "state.bootstrap", None, json!({})),
        Case::new("mailbox.list", "mailbox.list", None, json!({"account": a})),
        Case::new("message.list.20", "message.list", None, list(20)).expecting(20),
        Case::new("message.list.200", "message.list", None, list(200)).expecting(200),
        Case::new(
            "message.list_window.200",
            "message.list_window",
            None,
            json!({"account": a, "mailbox": "Bulk", "anchor": {"edge": "start"}, "after": 200}),
        )
        .expecting(200),
        // The filter walks the whole mailbox; `invoice` is one of the
        // fixture's 24 subject words, so it keeps more than 200 rows.
        Case::new(
            "message.list_window.filtered",
            "message.list_window",
            None,
            json!({"account": a, "mailbox": "Bulk", "anchor": {"edge": "start"}, "after": 200,
                   "filter": {"text": "invoice"}}),
        )
        .expecting(200),
        Case::new(
            "message.window_ids",
            "message.window_ids",
            None,
            json!({"account": a, "mailbox": "Bulk", "filter": {"text": "invoice"}}),
        ),
        // Select all with no filter: every id of the mailbox, the largest
        // answer the method gives.
        Case::new(
            "message.window_ids.all",
            "message.window_ids",
            None,
            json!({"account": a, "mailbox": "Bulk"}),
        ),
        Case::new(
            "message.get.nobody",
            "message.get",
            None,
            get("Bulk/1", false),
        ),
        Case::new(
            "message.get.plain",
            "message.get",
            None,
            get("Bulk/1", true),
        ),
        Case::new(
            "message.get.html",
            "message.get",
            None,
            get("Bulk/16", true),
        ),
        Case::new(
            "message.html",
            "message.html",
            None,
            json!({"account": a, "id": "Bulk/16"}),
        ),
        // The desktop's HTML-mode open of a plain message: one request that
        // answers its text (`text_fallback`); a daemon without the key
        // refuses it, which the client follows with a `message.get`.
        Case::new(
            "message.html.plain",
            "message.html",
            None,
            json!({"account": a, "id": "Bulk/1", "text_fallback": true, "body_limit": 65536}),
        )
        .tolerant(),
        // The TUI preview's open of a row: a capped body and its note in one
        // `message.get`.
        Case::new(
            "message.get.open",
            "message.get",
            None,
            json!({"account": a, "id": "Bulk/16", "body": true, "body_limit": 65536, "note": true}),
        ),
        Case::new(
            "message.get.10mib",
            "message.get",
            None,
            get("inbox/900001", true),
        ),
        Case::new(
            "message.search.common",
            "message.search",
            None,
            search("body:concrete"),
        )
        .expecting(SEARCH_LIMIT),
        Case::new(
            "message.search.rare",
            "message.search",
            None,
            search("body:zolvertrix"),
        )
        .expecting(RARE_HITS),
        Case::new(
            "message.list_stream",
            "message.list_stream",
            Some("message.rows"),
            bulk.clone(),
        ),
        Case::new(
            "message.list_conversations",
            "message.list_conversations",
            Some("message.conversations"),
            bulk,
        ),
    ]
}

// ---------------------------------------------------------------------------
// The CLI
// ---------------------------------------------------------------------------

/// How many times each CLI command is timed; the median is the headline.
const CLI_RUNS: usize = 20;

/// The one-shot commands a user types most, each timed end to end (process
/// start to exit, output to `/dev/null`), then run once more through a
/// counting proxy for its daemon round trips.
fn cli(
    mp: &Path,
    paths: &Paths,
    scale: &str,
    metrics: &mut Vec<Metric>,
    calib: &mut Vec<f64>,
) -> Result<()> {
    let commands = cli_commands();
    let invoke = |args: &[&str], check: bool| invoke(mp, paths, args, check);
    for (_, args) in &commands {
        invoke(args, true)?;
    }
    // Round robin with a calibration sample per round, as for the methods.
    let mut runs = vec![(Vec::new(), Vec::new(), Vec::new()); commands.len()];
    for _ in 0..CLI_RUNS {
        calibrate(calib, 1)?;
        for ((_, args), (samples, own, daemon)) in commands.iter().zip(&mut runs) {
            let (own0, daemon0) = (children_cpu_ms(), daemon_cpu_ms()?);
            samples.push(ms(invoke(args, false)?));
            own.push(children_cpu_ms() - own0);
            daemon.push(daemon_cpu_ms()? - daemon0);
        }
    }
    for ((label, _), (samples, own, daemon)) in commands.iter().zip(&runs) {
        metrics.push(dist(&format!("cli.{label}.wall"), scale, "ms", samples));
        metrics.push(dist(&format!("cli.{label}.cpu"), scale, "ms", own));
        metrics.push(dist(
            &format!("cli.{label}.daemon_cpu"),
            scale,
            "ms",
            daemon,
        ));
    }

    // Round trips: the proxy takes the socket's own path, so the CLI's
    // identity check (the daemon compares the directories as strings) sees
    // nothing different; the daemon keeps listening on the renamed inode.
    let socket = paths.socket();
    let real = socket.with_file_name("daemon.real.sock");
    std::fs::rename(&socket, &real)?;
    let counted = (|| -> Result<()> {
        let proxy = Proxy::start(&socket, &real)?;
        for (label, args) in &commands {
            let (r0, b0, c0) = proxy.counters.snapshot();
            invoke(args, true)?;
            // The pumps finish copying after the client exits.
            std::thread::sleep(Duration::from_millis(20));
            let (r1, b1, c1) = proxy.counters.snapshot();
            metrics.push(value(
                &format!("cli.{label}.round_trips"),
                scale,
                "requests",
                (r1 - r0) as f64,
            ));
            metrics.push(value(
                &format!("cli.{label}.connections"),
                scale,
                "connections",
                (c1 - c0) as f64,
            ));
            metrics.push(value(
                &format!("cli.{label}.bytes"),
                scale,
                "B",
                (b1 - b0) as f64,
            ));
        }
        Ok(())
    })();
    let _ = std::fs::remove_file(&socket);
    std::fs::rename(&real, &socket)?;
    counted
}

/// One CLI command on the fixture copy at `paths`, timed from spawn to exit
/// with its output thrown away; `check` insists on success.
fn invoke(mp: &Path, paths: &Paths, args: &[&str], check: bool) -> Result<Duration> {
    let mut cmd = Command::new(mp);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null());
    cmd.stderr(if check { Stdio::piped() } else { Stdio::null() });
    paths.env(&mut cmd);
    let began = Instant::now();
    let out = cmd.output()?;
    let took = began.elapsed();
    if check && !out.status.success() {
        bail!(
            "mp {} failed ({}): {}",
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(took)
}

/// The commands [`cli`] and the A/B mode time.
fn cli_commands() -> Vec<(&'static str, Vec<&'static str>)> {
    vec![
        ("version", vec!["--version"]),
        (
            "list.20",
            vec![
                "mail",
                "list",
                "-A",
                "alpha",
                "--mailbox",
                "Bulk",
                "-n",
                "20",
            ],
        ),
        (
            "list.5000",
            vec![
                "mail",
                "list",
                "-A",
                "alpha",
                "--mailbox",
                "Bulk",
                "-n",
                "5000",
            ],
        ),
        ("list.all_mailboxes", vec!["mail", "list", "-A", "alpha"]),
        ("list.count", vec!["mail", "list", "-A", "alpha", "-n", "0"]),
        ("drafts", vec!["draft", "list", "-A", "alpha"]),
        ("notes", vec!["notes", "list"]),
        ("calendar", vec!["calendar", "list"]),
        (
            "search.local",
            vec![
                "mail",
                "search",
                "--local",
                "body:zolvertrix",
                "-n",
                "100",
                "-A",
                "alpha",
            ],
        ),
        (
            "show",
            vec![
                "mail",
                "show",
                "-A",
                "alpha",
                "inbox/<alpha-inbox-42@fixture.invalid>",
            ],
        ),
    ]
}

/// `args` of [`cli_commands`] as a binary from before 0.14 spells them, when
/// `flat` says the side's `mp` predates the nested commands (PERSO-436).
fn spelled_for(args: &[&'static str], flat: bool) -> Vec<&'static str> {
    if !flat {
        return args.to_vec();
    }
    let old: &[&'static str] = match args {
        ["mail", "list", ..] => &["list-messages"],
        ["draft", "list", ..] => &["list"],
        ["mail", "search", ..] => &["search"],
        ["mail", "show", ..] => &["show"],
        _ => return args.to_vec(),
    };
    old.iter().chain(&args[2..]).copied().collect()
}

/// Whether `mp` predates 0.14's nested commands: it still knows the flat
/// `list-messages`. Asking for `mail --help` cannot tell, since a flat `mp`
/// reads `mail` as a draft selector and prints its own help.
fn flat_commands(mp: &Path) -> bool {
    Command::new(mp)
        .args(["list-messages", "--help"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

// ---------------------------------------------------------------------------
// Reads under a writer
// ---------------------------------------------------------------------------

/// A thread of this process ingesting rows into `alpha/Bulk` of one fixture
/// copy through the sync's own [`ingest_message`], the way a sync pass
/// writes, until it is finished.
struct Ingest {
    stop: Arc<AtomicBool>,
    written: Arc<AtomicU64>,
    handle: std::thread::JoinHandle<Result<()>>,
}

impl Ingest {
    /// Start ingesting, and return once the first row is in.
    fn start(paths: &Paths) -> Result<Ingest> {
        use mailypoppins::ingest::{ingest_message, IngestInput};
        use mailypoppins::parse::FetchedEmail;
        use mailypoppins::store::{BlobStore, Store};
        use mailypoppins::types::MessageFlags;

        let dir = paths.data.join("accounts").join("alpha");
        let stop = Arc::new(AtomicBool::new(false));
        let written = Arc::new(AtomicU64::new(0));
        let (s, w) = (stop.clone(), written.clone());
        let handle = std::thread::spawn(move || -> Result<()> {
            let store = Store::open(dir.join("store.sqlite3"))?;
            let blobs = BlobStore::new(dir.join("blobs"));
            let mut i: i64 = 0;
            while !s.load(Ordering::SeqCst) {
                let email = FetchedEmail {
                    from: format!("Writer {i} <writer{i}@fixture.invalid>"),
                    to: "alpha@fixture.invalid".to_string(),
                    cc: None,
                    reply_to: None,
                    bcc: None,
                    subject: format!("written under load {i}"),
                    date: "Tue, 01 Dec 2026 10:00:00 +0000".to_string(),
                    body_text: "concrete formwork pour schedule for the east core\n".repeat(20),
                    html_body: None,
                    has_attachments: false,
                    server_has_attachments: None,
                    message_id: Some(format!("<perf-writer-{i}@fixture.invalid>")),
                    attachments: Vec::new(),
                    flags: MessageFlags::seen(false),
                    calendar_ics: None,
                    event: None,
                };
                ingest_message(
                    &store,
                    &blobs,
                    &IngestInput {
                        account: "alpha",
                        mailbox: "Bulk",
                        uid: 10_000_000 + i,
                        email: &email,
                        raw: None,
                    },
                )?;
                i += 1;
                w.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        });
        let began = Instant::now();
        while written.load(Ordering::SeqCst) == 0 {
            if handle.is_finished() || began.elapsed() > Duration::from_secs(60) {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(Ingest {
            stop,
            written,
            handle,
        })
    }

    /// Stop, and return the rows written.
    fn finish(self) -> Result<u64> {
        let rows = self.written.load(Ordering::SeqCst);
        self.stop.store(true, Ordering::SeqCst);
        self.handle
            .join()
            .map_err(|_| anyhow!("the writer thread panicked"))??;
        Ok(rows)
    }
}

/// The reads timed while an [`Ingest`] runs.
fn writer_reads() -> [(&'static str, &'static str, Value); 2] {
    [
        (
            "message.get.plain",
            "message.get",
            json!({"account": "alpha", "id": "Bulk/1", "body": true}),
        ),
        (
            "message.list.20",
            "message.list",
            json!({"account": "alpha", "mailbox": "Bulk", "limit": 20}),
        ),
    ]
}

/// Warm reads while an [`Ingest`] writes into the store the daemon reads.
/// Last in the run, so its extra rows touch no other metric.
fn writer(
    wire: &mut Wire,
    paths: &Paths,
    scale: &str,
    metrics: &mut Vec<Metric>,
    calib: &mut Vec<f64>,
) -> Result<()> {
    let ingest = Ingest::start(paths)?;
    let measured = Instant::now();
    let reads = writer_reads();
    // Round robin with a calibration sample per round, as for the methods.
    let mut samples = vec![Vec::with_capacity(WARM_RUNS); reads.len()];
    let mut outcome = Ok(());
    'rounds: for _ in 0..WARM_RUNS {
        if let Err(e) = calibrate(calib, 1) {
            outcome = Err(e);
            break;
        }
        for ((label, method, params), samples) in reads.iter().zip(&mut samples) {
            match wire.call(method, params.clone()) {
                Ok(a) if a.result.is_ok() => samples.push(ms(a.elapsed)),
                Ok(a) => {
                    outcome = Err(anyhow!(
                        "{label} under a writer refused: {:?}",
                        a.result.err()
                    ));
                    break 'rounds;
                }
                Err(e) => {
                    outcome = Err(e);
                    break 'rounds;
                }
            }
        }
    }
    for ((label, _, _), samples) in reads.iter().zip(&samples) {
        metrics.push(dist(
            &format!("writer.{label}.latency"),
            scale,
            "ms",
            samples,
        ));
    }
    let secs = measured.elapsed().as_secs_f64();
    let rows = ingest.finish()? as f64;
    metrics.push(value(
        "writer.insert_rate",
        scale,
        "rows/s",
        rows / secs.max(1e-9),
    ));
    outcome
}

// ---------------------------------------------------------------------------
// The TUI
// ---------------------------------------------------------------------------

/// How long one TUI driver may run in all before the run fails: each of its
/// steps has its own budget, this one catches a call that never returns.
const TUI_LIMIT: Duration = Duration::from_secs(300);

/// Run the TUI driver as a child on this fixture's environment and take its
/// metrics; `count` routes it through a counting proxy instead of timing it.
fn tui_pass(paths: &Paths, scale: &str, count: bool, metrics: &mut Vec<Metric>) -> Result<()> {
    let flags: &[&str] = if count { &["--count"] } else { &[] };
    let text = tui_driver(
        &std::env::current_exe()?,
        paths,
        DAEMON_PID.load(Ordering::SeqCst),
        flags,
    )?;
    let line = text
        .lines()
        .rev()
        .find(|l| l.starts_with('['))
        .ok_or_else(|| anyhow!("the TUI driver printed no metrics"))?;
    let mut found: Vec<Metric> = serde_json::from_str(line)?;
    for m in &mut found {
        m.scale = scale.to_string();
    }
    metrics.extend(found);
    Ok(())
}

/// One run of the TUI driver of the `perfbench` at `exe` on the daemon of
/// `paths` (process `daemon_pid`, whose CPU the driver adds to its own), with
/// `flags`: what it printed.
fn tui_driver(exe: &Path, paths: &Paths, daemon_pid: u32, flags: &[&str]) -> Result<String> {
    let mut cmd = Command::new(exe);
    cmd.arg("tui")
        .arg("--socket")
        .arg(paths.socket())
        .args(flags);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    paths.env(&mut cmd);
    cmd.env("PERFBENCH_DAEMON_PID", daemon_pid.to_string());
    let mut child = cmd.spawn()?;
    let mut stdout = child.stdout.take().expect("piped stdout");
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        stdout.read_to_string(&mut text).map(|_| text)
    });
    let began = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if began.elapsed() > TUI_LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            bail!("the TUI driver was still running after {TUI_LIMIT:?} and was killed");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if !status.success() {
        bail!("the TUI driver failed ({status})");
    }
    reader
        .join()
        .map_err(|_| anyhow!("the TUI driver's reader panicked"))?
        .map_err(Into::into)
}

/// The in-process TUI: the real `App`, `ui::view` and daemon session, drawn
/// on a `TestBackend` and driven by key events, with the background work the
/// TUI's run loop does (bootstrap, account opens, mailbox loads) done inline.
mod tui {
    use super::*;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{mpsc, OnceLock};

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use mp_client::{ClientInfo, ClientKind, Connection, Identity};
    use mp_tui::app::{mailbox_key, Action, App, BgResult, EntryKey, Message};
    use mp_tui::events::Subscription;
    use mp_tui::queries;
    use mp_tui::session::{Connector, Session};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    /// The socket the TUI's session dials (the counting proxy's under
    /// `--count`): a static because [`Connector`]'s halves are plain function
    /// pointers.
    static SOCKET: OnceLock<PathBuf> = OnceLock::new();

    /// The daemon's own socket, which the checker's session dials, so what
    /// it asks is never counted as the TUI's.
    static DIRECT: OnceLock<PathBuf> = OnceLock::new();

    const WIDTH: u16 = 200;
    const HEIGHT: u16 = 50;

    /// How long one step may take to show its preview before the run fails.
    const PREVIEW_BUDGET: Duration = Duration::from_secs(20);

    /// Moves per burst, pressed with no frame between them, the way a held
    /// key reaches the run loop's coalescing drain.
    const BURST: usize = 20;

    /// Bursts per pass.
    const BURSTS: usize = 10;

    fn identity() -> Identity {
        Identity {
            data_dir: std::env::var_os("MAILYPOPPINS_DATA_DIR")
                .map(PathBuf::from)
                .unwrap_or_default(),
            config_dir: std::env::var_os("MAILYPOPPINS_CONFIG_DIR")
                .map(PathBuf::from)
                .unwrap_or_default(),
        }
    }

    fn open() -> Pin<Box<dyn Future<Output = Connection> + Send>> {
        dial(SOCKET.get().expect("socket set before the session").clone())
    }

    fn open_direct() -> Pin<Box<dyn Future<Output = Connection> + Send>> {
        dial(DIRECT.get().expect("socket set before the session").clone())
    }

    fn dial(socket: PathBuf) -> Pin<Box<dyn Future<Output = Connection> + Send>> {
        Box::pin(async move {
            let info = ClientInfo {
                kind: ClientKind::Tui,
                app_version: env!("CARGO_PKG_VERSION").to_string(),
            };
            match Connection::open_with(
                &socket,
                info,
                identity(),
                &["message.list_stream", "message.list_conversations"],
                mp_tui::patch::OPTIONAL_CAPABILITIES,
                Duration::from_secs(30),
            )
            .await
            {
                Ok((connection, _)) => connection,
                Err(e) => {
                    eprintln!("[perfbench tui] no session on {}: {e}", socket.display());
                    std::process::exit(4);
                }
            }
        })
    }

    /// What a [`Connector`]'s reopen half resolves to.
    type Reopened = Option<(Connection, String)>;

    fn reopen() -> Pin<Box<dyn Future<Output = Reopened> + Send>> {
        Box::pin(async { None })
    }

    fn key(c: char) -> Message {
        Message::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))
    }

    fn press(app: &mut App, c: char) {
        let mut msg = Some(key(c));
        while let Some(m) = msg {
            msg = app.update(m);
        }
    }

    /// Run the queued actions the way the run loop's executor does: every
    /// action that is daemon calls and no terminal through the command layer
    /// the executor calls first, and a mailbox load inline (the executor's
    /// background thread, joined). What is left needs a terminal or a mail
    /// server; its name goes to `skipped`, so a step that queues one fails
    /// instead of being timed without its work. Answers the list reads run.
    fn pump(app: &mut App, skipped: &mut Vec<String>) -> Result<usize> {
        let mut reads = 0;
        while let Some(action) = app.pending_actions.pop_front() {
            let handle = app
                .session
                .as_ref()
                .map(Session::handle)
                .ok_or_else(|| anyhow!("no session"))?;
            let Action::LoadMailbox {
                mailbox_idx,
                generation,
            } = action
            else {
                if !mp_tui::commands::dispatch(app, &handle, &action) {
                    let name = format!("{action:?}");
                    let end = name.find(['(', ' ', '{']).unwrap_or(name.len());
                    skipped.push(name[..end].to_string());
                }
                continue;
            };
            let mb = app
                .mailboxes
                .get(mailbox_idx)
                .ok_or_else(|| anyhow!("a load of mailbox {mailbox_idx}, which is not there"))?;
            let mailbox = mailbox_key(mb);
            let account = app.account_config.name.clone();
            let expanded = app
                .mailbox_lists_conversations(mailbox_idx)
                .then(|| app.expanded_threads());
            let entries = queries::list_mailbox(&handle, &account, &mailbox, expanded.as_deref())?;
            reads += 1;
            app.bg_count += 1;
            let account_index = app.active_account;
            mp_tui::bg::handle_bg_result(
                app,
                BgResult::MailboxLoaded {
                    account_index,
                    mailbox_idx,
                    generation,
                    entries,
                },
            );
        }
        Ok(reads)
    }

    /// The test backend's screen as text, one line per row.
    fn screen(terminal: &Terminal<TestBackend>) -> String {
        let buffer = terminal.backend().buffer();
        let width = usize::from(buffer.area.width.max(1));
        let mut text = String::with_capacity(buffer.content.len() + 64);
        for row in buffer.content.chunks(width) {
            for cell in row {
                text.push_str(cell.symbol());
            }
            text.push('\n');
        }
        text
    }

    /// A run of whole words, at most 40 characters, from the start of the
    /// first line of `body` long enough to tell one message from another.
    /// It starts a line, so the preview pane's wrap cannot split it.
    fn snippet(body: &str) -> Option<String> {
        let line = body.lines().map(str::trim).find(|l| l.len() >= 12)?;
        let mut out = String::new();
        for word in line.split_whitespace() {
            if !out.is_empty() && out.len() + 1 + word.len() > 40 {
                break;
            }
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(word);
        }
        Some(out)
    }

    /// The text the preview of the row under the cursor must show, read on
    /// the checker's own session with the call the preview memo makes.
    fn expected_preview(app: &App, direct: &dyn mp_client::queries::Queries) -> Result<String> {
        let entry = app
            .selected_email()
            .ok_or_else(|| anyhow!("no row under the cursor"))?;
        let Some(EntryKey::Msg(msg)) = entry.key() else {
            bail!("the row under the cursor is not a message");
        };
        let account = &app.account_config.name;
        let body = if entry.member_mailbox().is_some() {
            queries::message_preview(direct, account, msg)?.and_then(|p| p.reading_text())
        } else {
            queries::message_body(direct, account, msg)?
        };
        body.as_deref()
            .and_then(snippet)
            .ok_or_else(|| anyhow!("{msg} has no body text to recognise its preview by"))
    }

    /// What one step (a key, or a burst of them) cost, up to the frame
    /// showing the preview of the row it landed on.
    struct Step {
        /// To the first frame with the cursor on its new row, in ms.
        cursor: f64,
        /// To the first frame showing that row's preview, in ms.
        preview: f64,
        /// The CPU of this process and the daemon over the step, in ms.
        cpu: f64,
        /// Daemon requests and bytes up to the preview frame (`--count`).
        requests: u64,
        bytes: u64,
        /// The most list rows one frame of the step built.
        rows_built: usize,
    }

    /// Everything a step needs besides the app.
    struct Rig<'a> {
        terminal: Terminal<TestBackend>,
        bg_rx: &'a mpsc::Receiver<BgResult>,
        direct: mp_client::session::QueryHandle,
        proxy: Option<&'a Proxy>,
    }

    fn cpu_now() -> Result<f64> {
        Ok(clock_ms(libc::CLOCK_PROCESS_CPUTIME_ID)? + daemon_cpu_ms()?)
    }

    /// Press `keys` with no frame between them, run what they queued, then
    /// drain and draw the way the run loop does until a frame shows the
    /// preview of the row under the cursor. The checker's read of the
    /// expected text is taken out of the time and the CPU.
    fn step(app: &mut App, rig: &mut Rig, keys: &[char]) -> Result<Step> {
        let counted = |proxy: Option<&Proxy>| {
            proxy.map_or((0, 0), |p| {
                let (r, b, _) = p.counters.snapshot();
                (r, b)
            })
        };
        let (r0, b0) = counted(rig.proxy);
        let from = app.list_index;
        let cpu0 = cpu_now()?;
        let began = Instant::now();
        let mut skipped = Vec::new();
        for &c in keys {
            press(app, c);
        }
        let (mut aside, mut aside_cpu) = (Duration::ZERO, 0.0);
        let (mut cursor, mut expected) = (None, None::<String>);
        let mut rows_built = 0;
        loop {
            while let Ok(result) = rig.bg_rx.try_recv() {
                mp_tui::bg::handle_bg_result(app, result);
            }
            pump(app, &mut skipped)?;
            if !skipped.is_empty() {
                bail!("{keys:?} queued {skipped:?}, which the driver cannot run");
            }
            mp_tui::ui::prepare(app);
            rig.terminal.draw(|f| mp_tui::ui::view(app, f))?;
            let at = ms(began.elapsed() - aside);
            rows_built = rows_built.max(mp_tui::ui::list_rows_built());
            // No keys (the settling step) moves nothing and waits only for
            // the preview.
            if cursor.is_none() && (keys.is_empty() || app.list_index != from) {
                cursor = Some(at);
            }
            if expected.is_none() {
                let (t, c) = (Instant::now(), cpu_now()?);
                expected = Some(expected_preview(app, &rig.direct)?);
                aside_cpu += cpu_now()? - c;
                aside += t.elapsed();
            }
            let want = expected.as_deref().unwrap_or_default();
            if let Some(cursor) = cursor.filter(|_| screen(&rig.terminal).contains(want)) {
                let (r1, b1) = counted(rig.proxy);
                return Ok(Step {
                    cursor,
                    preview: at,
                    cpu: cpu_now()? - cpu0 - aside_cpu,
                    requests: r1 - r0,
                    bytes: b1 - b0,
                    rows_built,
                });
            }
            if began.elapsed() > PREVIEW_BUDGET + aside {
                bail!(
                    "{keys:?} from row {from}: no frame showed the cursor moved ({}) and the preview {want:?} within {PREVIEW_BUDGET:?}",
                    cursor.is_some()
                );
            }
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    /// The `Bulk` rows the change pass stars, marks read and unread, and
    /// moves, which no other step of the TUI's run reads. A star moves no
    /// count; a read moves the unread count, whose invalidate re-streams a
    /// conversation list on today's path.
    const CHANGE_FLAGGED: &str = "Bulk/7";
    const CHANGE_READ: &str = "Bulk/8";
    const CHANGE_MOVED: &str = "Bulk/9";

    /// Changes of each kind per list mode and promise: even, so the starred
    /// row ends unstarred, the read row read and the moved one back in
    /// `Bulk`; half the moves leave `Bulk` (`move_out`), half come back
    /// (`move_in`).
    const CHANGES: usize = 6;

    /// How long the TUI hears nothing before one change is all in: the counts
    /// invalidate comes from a debounced pass after the write.
    const CHANGE_QUIET: Duration = Duration::from_millis(1500);

    /// How long one change may take to go quiet before the run fails.
    const CHANGE_BUDGET: Duration = Duration::from_secs(120);

    /// Drain the daemon's events, the background results and the queued work,
    /// drawing as the run loop does, until nothing came for [`CHANGE_QUIET`]:
    /// the list reads it ran.
    fn settle(app: &mut App, rig: &mut Rig, events: &Subscription) -> Result<usize> {
        let door = app
            .session
            .as_ref()
            .map(Session::handle)
            .ok_or_else(|| anyhow!("no session"))?;
        let (began, mut heard) = (Instant::now(), Instant::now());
        let (mut reads, mut skipped) = (0, Vec::new());
        loop {
            let mut busy = mp_tui::events::drain(app, &door, events) > 0;
            while let Ok(result) = rig.bg_rx.try_recv() {
                mp_tui::bg::handle_bg_result(app, result);
                busy = true;
            }
            busy |= !app.pending_actions.is_empty();
            reads += pump(app, &mut skipped)?;
            if !skipped.is_empty() {
                bail!("a change queued {skipped:?}, which the driver cannot run");
            }
            if busy {
                mp_tui::ui::prepare(app);
                rig.terminal.draw(|f| mp_tui::ui::view(app, f))?;
                heard = Instant::now();
            } else if heard.elapsed() >= CHANGE_QUIET {
                return Ok(reads);
            }
            if began.elapsed() > CHANGE_BUDGET {
                bail!("a change was still arriving after {CHANGE_BUDGET:?}");
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// What changes another client made cost this TUI, one sample per change.
    #[derive(Default)]
    struct Costs {
        list_reads: Vec<f64>,
        requests: Vec<f64>,
        bytes: Vec<f64>,
    }

    /// Make one change on the checker's session, `method` with `params`, and
    /// count what the TUI read and sent until it went quiet: its answer.
    fn change(
        app: &mut App,
        rig: &mut Rig,
        events: &Subscription,
        costs: &mut Costs,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        let proxy = rig
            .proxy
            .ok_or_else(|| anyhow!("the change pass counts, so runs under --count only"))?;
        let (r0, b0, _) = proxy.counters.snapshot();
        let answer = rig
            .direct
            .call(method, params)
            .map_err(|e| anyhow!("{method} refused: {e}"))?;
        let reads = settle(app, rig, events)?;
        let (r1, b1, _) = proxy.counters.snapshot();
        costs.list_reads.push(reads as f64);
        costs.requests.push((r1 - r0) as f64);
        costs.bytes.push((b1 - b0) as f64);
        Ok(answer)
    }

    /// What a flag change and a move another client made cost this TUI
    /// (T3), in the flat and the conversation list: with neither promise, as
    /// before any daemon named one (`today`); with the promises the daemon
    /// named at the handshake (`named`); and with both taken as named
    /// (`patched`), which no daemon names yet for the conversation list. The
    /// tests pin that without a promise the requests are today's. With one,
    /// the held list must stay a fresh read's.
    fn changes(
        app: &mut App,
        rig: &mut Rig,
        events: &Subscription,
        metrics: &mut Vec<Metric>,
    ) -> Result<()> {
        let named = (app.patches.list, app.patches.conversations);
        let mut moving: Option<String> = None;
        // The read row starts read, so each measured `message.set_read`
        // changes it and moves the unread count.
        rig.direct
            .call(
                "message.set_read",
                json!({"account": "alpha", "id": CHANGE_READ, "read": true, "settle": false}),
            )
            .map_err(|e| anyhow!("message.set_read refused: {e}"))?;
        for conversations in [false, true] {
            app.set_conversation_mode(conversations);
            for (promise, (list, threads)) in [
                ("today", (false, false)),
                ("named", named),
                ("patched", (true, true)),
            ] {
                app.patches.list = list;
                app.patches.conversations = threads;
                let promised = if conversations { threads } else { list };
                settle(app, rig, events)?;
                let (mut flag, mut read) = (Costs::default(), Costs::default());
                let (mut move_out, mut move_in) = (Costs::default(), Costs::default());
                for i in 0..CHANGES {
                    change(
                        app,
                        rig,
                        events,
                        &mut flag,
                        "message.set_flag",
                        json!({"account": "alpha", "id": CHANGE_FLAGGED, "flagged": i % 2 == 0, "settle": false}),
                    )?;
                    change(
                        app,
                        rig,
                        events,
                        &mut read,
                        "message.set_read",
                        json!({"account": "alpha", "id": CHANGE_READ, "read": i % 2 == 1, "settle": false}),
                    )?;
                    let (destination, moved) = if i % 2 == 0 {
                        ("archive", &mut move_out)
                    } else {
                        ("Bulk", &mut move_in)
                    };
                    let mut params =
                        json!({"account": "alpha", "destination": destination, "settle": false});
                    match &moving {
                        Some(selector) => params["selector"] = json!(selector),
                        None => params["id"] = json!(CHANGE_MOVED),
                    }
                    let result = change(app, rig, events, moved, "message.move", params)?;
                    let selector = result["moved_to"]["selector"].as_str().ok_or_else(|| {
                        anyhow!("message.move answered no moved_to.selector: {result}")
                    })?;
                    moving = Some(selector.to_string());
                }
                if promised {
                    held_is_fresh(app, rig)?;
                }
                let mode = if conversations {
                    "conversations"
                } else {
                    "flat"
                };
                for (kind, costs) in [
                    ("flag", flag),
                    ("read", read),
                    ("move_out", move_out),
                    ("move_in", move_in),
                ] {
                    let name = format!("tui.change.{kind}.{mode}.{promise}");
                    for (what, unit, samples) in [
                        ("list_reads", "requests", &costs.list_reads),
                        ("requests", "requests", &costs.requests),
                        ("bytes", "B", &costs.bytes),
                    ] {
                        metrics.push(dist(&format!("{name}.{what}"), "?", unit, samples));
                    }
                }
            }
        }
        Ok(())
    }

    /// The rows the TUI holds are a fresh read's, by key and in order, read
    /// on the checker's session.
    fn held_is_fresh(app: &App, rig: &Rig) -> Result<()> {
        let mailbox = app
            .current_local_mailbox_key()
            .ok_or_else(|| anyhow!("no open mailbox"))?;
        let expanded = app.conversation_mode().then(|| app.expanded_threads());
        let fresh = queries::list_mailbox(
            &rig.direct,
            &app.account_config.name,
            &mailbox,
            expanded.as_deref(),
        )?;
        let keys = |rows: &[mp_tui::app::EmailEntry]| -> Vec<Option<EntryKey>> {
            rows.iter().map(|e| e.key()).collect()
        };
        if keys(&app.emails) != keys(&fresh) {
            bail!(
                "after the patched changes the TUI holds {} rows of {mailbox}, a fresh read {}, or another order",
                app.emails.len(),
                fresh.len()
            );
        }
        Ok(())
    }

    pub fn main(socket: &Path, count: bool, down: usize, up: usize, samples: bool) -> Result<()> {
        let began = Instant::now();
        if let Some(pid) = std::env::var("PERFBENCH_DAEMON_PID")
            .ok()
            .and_then(|p| p.parse().ok())
        {
            DAEMON_PID.store(pid, Ordering::SeqCst);
        }
        let root = PathBuf::from(std::env::var_os("HOME").ok_or_else(|| anyhow!("HOME unset"))?);
        let proxy = if count {
            let listen = root.join("proxy.sock");
            let proxy = Proxy::start(&listen, socket)?;
            SOCKET.set(listen).ok();
            Some(proxy)
        } else {
            SOCKET.set(socket.to_path_buf()).ok();
            None
        };
        DIRECT.set(socket.to_path_buf()).ok();
        let counted = || {
            proxy.as_ref().map_or((0.0, 0.0), |p| {
                let (r, b, _) = p.counters.snapshot();
                (r as f64, b as f64)
            })
        };

        let mut session = Session::connect(Connector { open, reopen })?;
        // The daemon's events, drained by the change pass only; until then
        // they wait in the stream, as a frame's worth does in the run loop.
        let events = session.events();
        let mut app = App::new();
        app.session = Some(session);
        app.terminal_width = WIDTH;
        app.terminal_height = HEIGHT;
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT))?;
        mp_tui::ui::prepare(&mut app);
        terminal.draw(|f| mp_tui::ui::view(&mut app, f))?;

        let (boot_tx, boot_rx) = mpsc::channel();
        app.session
            .as_ref()
            .expect("session")
            .dispatch_bootstrap(move |r| {
                let _ = boot_tx.send(r);
            });
        let (bg_tx, bg_rx) = mpsc::channel::<BgResult>();
        for (i, acct) in app.accounts.iter().enumerate() {
            let name = acct.account_config.name.clone();
            let mailboxes = acct.mailboxes.clone();
            let tx = bg_tx.clone();
            let handle = app.session.as_ref().expect("session").handle();
            app.bg_count += 1;
            std::thread::spawn(move || {
                let credentials = queries::account_credentials(&handle, &name).ok();
                let counts = queries::mailbox_counts_once_open(&handle, &name, &mailboxes)
                    .unwrap_or_else(|_| queries::MailboxCounts::zero(mailboxes.len()));
                let _ = tx.send(BgResult::AccountOpened {
                    account_index: i,
                    counts,
                    credentials,
                });
            });
        }
        // What startup queues that needs a mail server (the auto-fetch) is
        // named on stderr and left out, as an offline fixture must.
        let mut startup_skipped = Vec::new();
        let accounts = app.accounts.len();
        let mut opened = 0;
        loop {
            while let Ok(result) = boot_rx.try_recv() {
                let bootstrap = result.map_err(|e| anyhow!("bootstrap: {e}"))?;
                app.apply_bootstrap(&bootstrap);
            }
            while let Ok(result) = bg_rx.try_recv() {
                if matches!(result, BgResult::AccountOpened { .. }) {
                    opened += 1;
                }
                mp_tui::bg::handle_bg_result(&mut app, result);
            }
            pump(&mut app, &mut startup_skipped)?;
            if opened == accounts && !app.emails.is_empty() {
                break;
            }
            if began.elapsed() > Duration::from_secs(120) {
                bail!("the TUI never showed a list ({opened}/{accounts} accounts open)");
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        mp_tui::ui::prepare(&mut app);
        terminal.draw(|f| mp_tui::ui::view(&mut app, f))?;
        let first_frame = ms(began.elapsed());
        let (first_requests, first_bytes) = counted();

        let direct = Session::connect(Connector {
            open: open_direct,
            reopen,
        })?;
        let mut rig = Rig {
            terminal,
            bg_rx: &bg_rx,
            direct: direct.handle(),
            proxy: proxy.as_ref(),
        };
        // The Inbox's first row is the fixture's 10 MiB message: what its
        // preview cost on top of the first frame, and what a move back onto
        // it costs, so a preview that read the whole body shows here.
        let first_preview = step(&mut app, &mut rig, &[])?;
        let (inbox_requests, inbox_bytes) = counted();
        let onto_10mib = if app.emails.len() > 1 {
            step(&mut app, &mut rig, &['j'])?;
            Some(step(&mut app, &mut rig, &['k'])?)
        } else {
            None
        };
        let (bulk_from_requests, bulk_from_bytes) = counted();

        // The big mailbox, by its digit.
        let bulk = app
            .mailboxes
            .iter()
            .position(|mb| mailbox_key(mb) == "Bulk")
            .ok_or_else(|| {
                let ids: Vec<String> = app.mailboxes.iter().map(mailbox_key).collect();
                anyhow!("no Bulk mailbox among {ids:?}")
            })?;
        if bulk >= 9 {
            bail!("Bulk is mailbox {}, past the digit keys", bulk + 1);
        }
        let t = Instant::now();
        press(&mut app, char::from(b'1' + bulk as u8));
        pump(&mut app, &mut startup_skipped)?;
        mp_tui::ui::prepare(&mut app);
        rig.terminal.draw(|f| mp_tui::ui::view(&mut app, f))?;
        let open_bulk = ms(t.elapsed());
        let (open_requests, open_bytes) = counted();
        let rows = app.emails.len();
        if !startup_skipped.is_empty() {
            eprintln!("[perfbench tui] startup actions left out: {startup_skipped:?}");
        }

        // The first row's preview, so the first timed move starts from a
        // settled screen.
        step(&mut app, &mut rig, &[])?;

        let mut metrics = Vec::new();
        let scale = "?";
        let (mut calib, mut cpus) = (Vec::new(), Vec::new());
        let mut moves = |c: char, n: usize, app: &mut App, rig: &mut Rig| -> Result<Vec<Step>> {
            let mut steps = Vec::with_capacity(n);
            for i in 0..n {
                if !count && i % 10 == 0 {
                    calibrate(&mut calib, 1)?;
                }
                let s = step(app, rig, &[c])?;
                cpus.push(s.cpu);
                steps.push(s);
            }
            Ok(steps)
        };
        let downs = moves('j', down, &mut app, &mut rig)?;
        let ups = moves('k', up, &mut app, &mut rig)?;
        let bursts = (0..BURSTS)
            .map(|_| step(&mut app, &mut rig, &['j'; BURST]))
            .collect::<Result<Vec<Step>>>()?;
        let of = |steps: &[Step], f: fn(&Step) -> f64| steps.iter().map(f).collect::<Vec<f64>>();
        let burst = format!("tui.burst{BURST}");
        let rows_built = downs
            .iter()
            .chain(&ups)
            .chain(&bursts)
            .map(|s| s.rows_built)
            .max()
            .unwrap_or(0);
        if count {
            // Exact: what the busiest frame of the pass built, against the
            // rows the list pane shows.
            metrics.push(value(
                "tui.rows_built_per_frame",
                scale,
                "rows",
                rows_built as f64,
            ));
            metrics.push(value(
                "tui.list_viewport_rows",
                scale,
                "rows",
                f64::from(app.list_viewport_rows),
            ));
            let all: Vec<Step> = downs.into_iter().chain(ups).collect();
            let requests = of(&all, |s| s.requests as f64);
            let bytes = of(&all, |s| s.bytes as f64);
            metrics.push(dist("tui.requests_per_move", scale, "requests", &requests));
            metrics.push(dist("tui.bytes_per_move", scale, "B", &bytes));
            let requests = of(&bursts, |s| s.requests as f64);
            let bytes = of(&bursts, |s| s.bytes as f64);
            metrics.push(dist(
                &format!("{burst}.requests"),
                scale,
                "requests",
                &requests,
            ));
            metrics.push(dist(&format!("{burst}.bytes"), scale, "B", &bytes));
            let at_first = [
                ("tui.first_full_frame.requests", "requests", first_requests),
                ("tui.first_full_frame.bytes", "B", first_bytes),
                ("tui.first_preview.requests", "requests", inbox_requests),
                ("tui.first_preview.bytes", "B", inbox_bytes),
                (
                    "tui.open_bulk.requests",
                    "requests",
                    open_requests - bulk_from_requests,
                ),
                ("tui.open_bulk.bytes", "B", open_bytes - bulk_from_bytes),
                ("tui.open_bulk.rows", "rows", rows as f64),
            ];
            for (name, unit, v) in at_first {
                metrics.push(value(name, scale, unit, v));
            }
            if let Some(onto) = &onto_10mib {
                metrics.push(value(
                    "tui.move_onto_10mib.requests",
                    scale,
                    "requests",
                    onto.requests as f64,
                ));
                metrics.push(value(
                    "tui.move_onto_10mib.bytes",
                    scale,
                    "B",
                    onto.bytes as f64,
                ));
            }
        } else {
            let (mut draws, mut draw_cpus) = (Vec::new(), Vec::new());
            for i in 0..WARM_RUNS {
                if i % 10 == 0 {
                    calibrate(&mut calib, 1)?;
                }
                let cpu0 = clock_ms(libc::CLOCK_THREAD_CPUTIME_ID)?;
                let t = Instant::now();
                mp_tui::ui::prepare(&mut app);
                rig.terminal.draw(|f| mp_tui::ui::view(&mut app, f))?;
                draws.push(ms(t.elapsed()));
                draw_cpus.push(clock_ms(libc::CLOCK_THREAD_CPUTIME_ID)? - cpu0);
            }
            metrics.push(dist("tui.move.cpu", scale, "ms", &cpus));
            metrics.push(dist("tui.draw_only.cpu", scale, "ms", &draw_cpus));
            metrics.push(value("tui.first_full_frame", scale, "ms", first_frame));
            metrics.push(value(
                "tui.first_preview",
                scale,
                "ms",
                first_frame + first_preview.preview,
            ));
            if let Some(onto) = &onto_10mib {
                metrics.push(value(
                    "tui.move_onto_10mib.preview",
                    scale,
                    "ms",
                    onto.preview,
                ));
            }
            metrics.push(value("tui.open_bulk", scale, "ms", open_bulk));
            for (dir, steps) in [("down", &downs), ("up", &ups)] {
                let name = format!("tui.move_{dir}");
                metrics.push(dist(
                    &format!("{name}.preview"),
                    scale,
                    "ms",
                    &of(steps, |s| s.preview),
                ));
                metrics.push(dist(
                    &format!("{name}.cursor"),
                    scale,
                    "ms",
                    &of(steps, |s| s.cursor),
                ));
            }
            metrics.push(dist(
                &format!("{burst}.preview"),
                scale,
                "ms",
                &of(&bursts, |s| s.preview),
            ));
            metrics.push(dist(
                &format!("{burst}.cursor"),
                scale,
                "ms",
                &of(&bursts, |s| s.cursor),
            ));
            metrics.push(dist("tui.draw_only", scale, "ms", &draws));
            metrics.push(dist(&format!("{CALIB}tui"), scale, "ms", &calib));
            if samples {
                let mut all = serde_json::Map::new();
                for (dir, steps) in [("down", &downs), ("up", &ups)] {
                    all.insert(
                        format!("tui.move_{dir}.preview"),
                        json!(of(steps, |s| s.preview)),
                    );
                    all.insert(
                        format!("tui.move_{dir}.cursor"),
                        json!(of(steps, |s| s.cursor)),
                    );
                }
                all.insert(
                    format!("{burst}.preview"),
                    json!(of(&bursts, |s| s.preview)),
                );
                all.insert(format!("{burst}.cursor"), json!(of(&bursts, |s| s.cursor)));
                all.insert("tui.move.cpu".into(), json!(cpus));
                all.insert("tui.draw_only".into(), json!(draws));
                all.insert("tui.draw_only.cpu".into(), json!(draw_cpus));
                all.insert("tui.first_full_frame".into(), json!([first_frame]));
                all.insert(
                    "tui.first_preview".into(),
                    json!([first_frame + first_preview.preview]),
                );
                if let Some(onto) = &onto_10mib {
                    all.insert("tui.move_onto_10mib.preview".into(), json!([onto.preview]));
                }
                all.insert("tui.open_bulk".into(), json!([open_bulk]));
                println!("{}", json!({ "samples": all }));
            }
        }
        let want = down - up + BURSTS * BURST;
        if app.list_index != want {
            bail!(
                "the cursor is at {} after {down} down, {up} up and {BURSTS} bursts of {BURST}, not at {want}: a key did not move it",
                app.list_index
            );
        }
        if count {
            let events = events
                .as_ref()
                .ok_or_else(|| anyhow!("the TUI's session gave no event stream"))?;
            changes(&mut app, &mut rig, events, &mut metrics)?;
        }
        println!("{}", serde_json::to_string(&metrics)?);
        drop(rig);
        drop(direct);
        drop(app);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Store work counts
// ---------------------------------------------------------------------------

/// Concurrent clients per kind in a parallel round, and the rounds: the
/// `mp mail show` / `mp mail list` bursts that left a daemon holding a parked
/// descriptor per connection it had ever opened at once.
const PARALLEL: usize = 16;
const PARALLEL_ROUNDS: usize = 3;

/// One parallel burst on `socket`: [`PARALLEL`] clients reading a message
/// and as many listing a mailbox, each on its own connection, three times.
fn parallel_rounds(paths: &Paths) -> Result<()> {
    let get = json!({"account": "alpha", "id": "Bulk/1", "body": true});
    let list = json!({"account": "alpha", "mailbox": "Bulk", "limit": 20});
    for _ in 0..PARALLEL_ROUNDS {
        let clients: Vec<_> = (0..2 * PARALLEL)
            .map(|i| {
                let paths = paths.clone();
                let (method, params) = if i % 2 == 0 {
                    ("message.get", get.clone())
                } else {
                    ("message.list", list.clone())
                };
                std::thread::spawn(move || -> Result<()> {
                    let mut wire = Wire::open(&paths.socket(), &paths)?;
                    if let Err(e) = wire.call(method, params)?.result {
                        bail!("{method} refused in a parallel round: {e}");
                    }
                    Ok(())
                })
            })
            .collect();
        for client in clients {
            client
                .join()
                .map_err(|_| anyhow!("a parallel client panicked"))??;
        }
    }
    Ok(())
}

/// The descriptors process `pid` holds on store files under `paths`: every
/// `store.sqlite3*` file, and the main database files alone (where SQLite
/// parks the descriptor of a closed connection while another connection of
/// the process holds a lock on the same file).
fn store_fds(pid: u32, paths: &Paths) -> Result<(f64, f64)> {
    let (mut all, mut main) = (0.0, 0.0);
    for entry in std::fs::read_dir(format!("/proc/{pid}/fd"))? {
        let Ok(target) = std::fs::read_link(entry?.path()) else {
            continue;
        };
        if !target.starts_with(&paths.data) {
            continue;
        }
        let name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if name.starts_with("store.sqlite3") {
            all += 1.0;
            if name.trim_end_matches(" (deleted)") == "store.sqlite3" {
                main += 1.0;
            }
        }
    }
    Ok((all, main))
}

/// The fixture copy the environment points at, as `run` set it for a child.
fn paths_from_env() -> Result<Paths> {
    let root = std::env::var_os("HOME").ok_or_else(|| anyhow!("no HOME"))?;
    Ok(Paths::of(Path::new(&root)))
}

/// Spawn `perfbench counts` on `paths` (the daemon `run` measured is
/// stopped by then: this one runs in the child's own process) and add its
/// metrics.
fn counts_pass(paths: &Paths, scale: &str, metrics: &mut Vec<Metric>) -> Result<()> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("counts")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    paths.env(&mut cmd);
    let out = cmd.output()?;
    if !out.status.success() {
        bail!("the counting daemon failed ({})", out.status);
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text
        .lines()
        .rev()
        .find(|l| l.starts_with('['))
        .ok_or_else(|| anyhow!("the counting daemon printed no metrics"))?;
    let mut found: Vec<Metric> = serde_json::from_str(line)?;
    for m in &mut found {
        m.scale = scale.to_string();
    }
    metrics.extend(found);
    Ok(())
}

/// The store work of every daemon method, counted exactly: the daemon runs
/// in this process, built with `mp-core`'s `test-support` (an example gets
/// the dev-dependency's features), so `store::counters` sees every
/// connection it opens and every statement it prepares. Load cannot move a
/// count, which is what makes them comparable across runs when no time is.
mod counts {
    use super::*;
    use mailypoppins::daemon::lifecycle::{dispatch, DaemonAction};
    use mailypoppins::store::counters;

    /// Calls per case after the warm-up; each count is per call.
    const CALLS: u64 = 5;

    fn per_call(label: &str, what: &str, unit: &str, n: u64) -> Metric {
        value(
            &format!("counts.{label}.{what}"),
            "",
            unit,
            n as f64 / CALLS as f64,
        )
    }

    fn report_sites(label: &str, delta: &counters::Counts) {
        for (site, n) in &delta.sites {
            eprintln!("[perfbench counts] {label}: {n} store open(s) at {site}");
        }
    }

    /// Read methods no timed pass calls, counted here as well: a thread
    /// and a message's parts, and `mailbox.list` with its listings.
    fn counted_only(noted: &str) -> Vec<Case> {
        let at = json!({"account": "alpha", "id": "Bulk/16"});
        let messages = json!({"limit": 20});
        vec![
            Case::new("message.thread", "message.thread", None, at.clone()),
            Case::new("message.attachments", "message.attachments", None, at),
            // The combined listing `mp mail list` asks for: every
            // mailbox of the account, then one of them.
            Case::new(
                "mailbox.list.messages",
                "mailbox.list",
                None,
                json!({"account": "alpha", "messages": messages.clone()}),
            ),
            Case::new(
                "mailbox.list.messages.bulk",
                "mailbox.list",
                None,
                json!({"account": "alpha", "mailbox": "Bulk", "messages": messages}),
            ),
        ]
        .into_iter()
        .chain(other_reads(noted))
        .collect()
    }

    /// Every other query a client sends that may read a store: calendar,
    /// contacts, notes, drafts, hooks, senders, the outbox, signatures,
    /// diagnostics, invitations, configuration. The fixture holds no
    /// event, invitation or draft, so those reads count the work they do
    /// before refusing.
    fn other_reads(noted: &str) -> Vec<Case> {
        let alpha = json!({"account": "alpha"});
        let at = json!({"account": "alpha", "id": "Bulk/16"});
        let note = json!({"account": "alpha", "selector": noted});
        vec![
            Case::new("calendar.list", "calendar.list", None, alpha.clone()),
            Case::new(
                "calendar.view",
                "calendar.view",
                None,
                json!({"start": "2026-01-01T00:00:00+00:00", "end": "2026-12-31T00:00:00+00:00"}),
            ),
            Case::new("calendar.reminders", "calendar.reminders", None, json!({})),
            Case::new(
                "event.get",
                "event.get",
                None,
                json!({"account": "alpha", "event": "perf-absent"}),
            ),
            Case::new(
                "contact.search",
                "contact.search",
                None,
                json!({"account": "alpha", "query": "a", "limit": 20}),
            ),
            Case::new("contact.stats", "contact.stats", None, alpha.clone()),
            Case::new("note.list", "note.list", None, json!({})),
            Case::new("note.get", "note.get", None, note),
            Case::new("note.export", "note.export", None, json!({})),
            Case::new("note.presets", "note.presets", None, json!({})),
            Case::new("draft.list", "draft.list", None, alpha.clone()),
            Case::new("draft.validate", "draft.validate", None, alpha.clone()),
            Case::new(
                "draft.preview",
                "draft.preview",
                None,
                json!({"account": "alpha", "id": "perf-absent"}),
            ),
            Case::new("hook.list", "hook.list", None, alpha.clone()),
            Case::new("sender.list", "sender.list", None, json!({})),
            Case::new("send.outbox_list", "send.outbox_list", None, alpha.clone()),
            Case::new("send.hold_status", "send.hold_status", None, alpha.clone()),
            Case::new("signature.list", "signature.list", None, alpha.clone()),
            Case::new("diagnostic.health", "diagnostic.health", None, json!({})),
            Case::new(
                "diagnostic.log_path",
                "diagnostic.log_path",
                None,
                json!({}),
            ),
            Case::new(
                "diagnostic.logs",
                "diagnostic.logs",
                None,
                json!({"lines": 20}),
            ),
            Case::new("message.ics", "message.ics", None, at.clone()),
            Case::new("message.invite", "message.invite", None, at),
            Case::new("config.get", "config.get", None, json!({})),
            Case::new("account.list", "account.list", None, json!({})),
            Case::new("account.credentials", "account.credentials", None, alpha),
        ]
        .into_iter()
        // A refusal is reported with its counts rather than ending the
        // pass: these reads are counted, not timed.
        .map(Case::tolerant)
        .collect()
    }

    /// What one write costs, counted once each (a write is not repeatable
    /// on the same message): a mark-read, a star and a move, through
    /// `mutate_with`. Run last, after the parallel rounds, since the move
    /// takes a message out of `Bulk`.
    fn writes(wire: &mut Wire, metrics: &mut Vec<Metric>) -> Result<()> {
        let id = json!("Bulk/40");
        let writes = [
            (
                "message.set_read",
                json!({"account": "alpha", "id": id, "read": true, "settle": false}),
            ),
            (
                "message.set_flag",
                json!({"account": "alpha", "id": id, "flagged": true, "settle": false}),
            ),
            (
                "message.move",
                json!({"account": "alpha", "id": id, "destination": "archive", "settle": false}),
            ),
        ];
        for (method, params) in writes {
            let before = counters::snapshot();
            let answer = wire.call(method, params)?;
            let delta = counters::snapshot().since(&before);
            if let Err(e) = &answer.result {
                eprintln!("[perfbench counts] {method}: refused: {e}");
            }
            report_sites(method, &delta);
            for (what, unit, n) in [
                ("store_opens", "opens", delta.opens),
                ("prepares", "stmts", delta.prepares),
            ] {
                metrics.push(value(
                    &format!("counts.write.{method}.{what}"),
                    "",
                    unit,
                    n as f64,
                ));
            }
        }
        Ok(())
    }

    /// Flag toggles of one row, each queued (`settle: false`, no server).
    const FLAG_CHANGES: u64 = 20;
    /// How long a watcher hears nothing before its events are all in: the
    /// counts events come from a debounced pass after the write.
    const EVENTS_QUIET: Duration = Duration::from_millis(1500);

    /// What a flag change costs on its write path and what it tells another
    /// client (D3b, design U3): `message.set_flag` on one row, toggled
    /// [`FLAG_CHANGES`] times, with its store opens, prepares and latency per
    /// call, and the bytes of every `state.event` a second, bootstrapped
    /// client hears, per change.
    fn flag_changes(wire: &mut Wire, paths: &Paths, metrics: &mut Vec<Metric>) -> Result<()> {
        let mut watcher = Wire::open(&paths.socket(), paths)?;
        if let Err(e) = watcher.call("state.bootstrap", json!({}))?.result {
            bail!("state.bootstrap refused: {e}");
        }
        let heard = |watcher: &mut Wire| watcher.events_until_quiet(EVENTS_QUIET);
        heard(&mut watcher)?;
        let toggle = |wire: &mut Wire, i: u64| -> Result<Answer> {
            let answer = wire.call(
                "message.set_flag",
                json!({"account": "alpha", "id": "Bulk/16", "flagged": i.is_multiple_of(2), "settle": false}),
            )?;
            if let Err(e) = &answer.result {
                bail!("message.set_flag refused: {e}");
            }
            Ok(answer)
        };
        // Two warm calls, which leave the row as it was.
        toggle(wire, 0)?;
        toggle(wire, 1)?;
        heard(&mut watcher)?;
        let before = counters::snapshot();
        let mut latency = Vec::new();
        for i in 0..FLAG_CHANGES {
            latency.push(ms(toggle(wire, i)?.elapsed));
        }
        let delta = counters::snapshot().since(&before);
        report_sites("message.set_flag", &delta);
        let (bytes, kinds) = heard(&mut watcher)?;
        eprintln!("[perfbench counts] the watcher heard {kinds:?} ({bytes} bytes) over {FLAG_CHANGES} flag changes");
        let per = |n: u64| n as f64 / FLAG_CHANGES as f64;
        metrics.push(value(
            "counts.message.set_flag.store_opens",
            "",
            "opens",
            per(delta.opens),
        ));
        metrics.push(value(
            "counts.message.set_flag.prepares",
            "",
            "stmts",
            per(delta.prepares),
        ));
        metrics.push(dist("counts.message.set_flag", "", "ms", &latency));
        metrics.push(value(
            "event.bytes_per_flag_change",
            "",
            "bytes",
            per(bytes),
        ));
        Ok(())
    }

    pub fn main() -> Result<()> {
        if !counters::COUNTING {
            bail!("this build cannot count: mp-core's test-support is off");
        }
        counters::arm();
        let paths = paths_from_env()?;
        let _ = std::fs::remove_file(paths.socket());
        std::thread::spawn(|| {
            let code = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map(|rt| {
                    rt.block_on(dispatch(DaemonAction::Run {
                        foreground_logs: false,
                    }))
                });
            eprintln!("[perfbench counts] the daemon ended: {code:?}");
        });
        let began = Instant::now();
        let mut wire = loop {
            match Wire::open(&paths.socket(), &paths) {
                Ok(wire) => break wire,
                Err(e) if began.elapsed() > Duration::from_secs(60) => {
                    return Err(e.context("the counting daemon did not answer"))
                }
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        };
        for account in ["alpha", "beta"] {
            until_ok(
                &mut wire,
                "mailbox.list",
                &json!({"account": account}),
                OPEN_LIMIT,
            )?;
        }
        let mut metrics = Vec::new();
        // The connections the daemon holds once both accounts answer: what
        // every later descriptor count is measured against.
        let started = counters::snapshot();
        report_sites("startup", &started.since(&counters::Counts::default()));
        let (all, main) = store_fds(std::process::id(), &paths)?;
        metrics.push(value(
            "counts.startup.store_opens",
            "",
            "opens",
            started.opens as f64,
        ));
        metrics.push(value("counts.startup.store_fds", "", "fds", all));
        metrics.push(value("counts.startup.store_db_fds", "", "fds", main));
        // A note on a stored message, so the note reads resolve it.
        let got = wire.call("message.get", json!({"account": "alpha", "id": "Bulk/16"}))?;
        let selector = got
            .result
            .as_ref()
            .ok()
            .and_then(|message| message.get("selector")?.as_str())
            .unwrap_or("Bulk/16")
            .to_string();
        let noted = wire.call(
            "note.set",
            json!({"account": "alpha", "selector": selector, "text": "perf"}),
        )?;
        if let Err(e) = &noted.result {
            eprintln!("[perfbench counts] note.set: refused: {e}");
        }
        for mut case in method_cases().into_iter().chain(counted_only(&selector)) {
            // Two warm calls: the first of a kind may fill a cache.
            let cold = counters::snapshot();
            case.hit(&mut wire)?;
            case.hit(&mut wire)?;
            report_sites(
                &format!("{} warm-up", case.label),
                &counters::snapshot().since(&cold),
            );
            let before = counters::snapshot();
            for _ in 0..CALLS {
                case.hit(&mut wire)?;
            }
            let delta = counters::snapshot().since(&before);
            if let Some(refusal) = &case.refusal {
                eprintln!("[perfbench counts] {}: refused: {refusal}", case.label);
            }
            report_sites(case.label, &delta);
            metrics.push(per_call(case.label, "store_opens", "opens", delta.opens));
            metrics.push(per_call(case.label, "prepares", "stmts", delta.prepares));
        }
        flag_changes(&mut wire, &paths, &mut metrics)?;
        let (all, main) = store_fds(std::process::id(), &paths)?;
        eprintln!("[perfbench counts] store descriptors before the parallel rounds: {all} ({main} on the databases)");
        let before = counters::snapshot();
        parallel_rounds(&paths)?;
        let delta = counters::snapshot().since(&before);
        report_sites("parallel", &delta);
        let (all, main) = store_fds(std::process::id(), &paths)?;
        metrics.push(value(
            "counts.parallel.store_opens",
            "",
            "opens",
            delta.opens as f64,
        ));
        metrics.push(value("counts.parallel.store_fds", "", "fds", all));
        metrics.push(value("counts.parallel.store_db_fds", "", "fds", main));
        writes(&mut wire, &mut metrics)?;
        println!("{}", serde_json::to_string(&metrics)?);
        std::io::stdout().flush()?;
        // The daemon's runtime has no stop of its own here; the process ends.
        std::process::exit(0)
    }
}

// ---------------------------------------------------------------------------
// The paired A/B mode
// ---------------------------------------------------------------------------

/// Calls of one reader in one round of [`readers`].
const READER_CALLS: usize = 10;
/// Readers at once.
const READERS: usize = 8;
/// Rounds of the parallel readers, each a pair.
const READER_ROUNDS: usize = 16;
/// Bootstrap resamples per interval.
const RESAMPLES: usize = 20_000;

/// The samples of one time metric taken in pairs: `old[i]` and `new[i]` ran
/// back to back, in alternating order.
struct Paired {
    name: String,
    old: Vec<f64>,
    new: Vec<f64>,
}

impl Paired {
    fn new(name: impl Into<String>) -> Paired {
        Paired {
            name: name.into(),
            old: Vec::new(),
            new: Vec::new(),
        }
    }

    fn push(&mut self, old: f64, new: f64) {
        self.old.push(old);
        self.new.push(new);
    }
}

/// One line of the A/B result: a statistic of a paired metric and its ratio
/// new/old with the interval.
#[derive(Serialize)]
struct AbRow {
    name: String,
    scale: String,
    stat: &'static str,
    unit: &'static str,
    n: usize,
    old: f64,
    new: f64,
    ratio: f64,
    lo: f64,
    hi: f64,
    verdict: String,
}

/// The ratio new/old of a paired metric and its bootstrap interval at
/// `level`: for `p50` the median of the per-pair ratios, which cancels a
/// drift both sides felt; for `p95` the ratio of the two 95th percentiles,
/// its pairs resampled together.
fn ratio_interval(p: &Paired, stat: &str, level: f64, rng: &mut impl rand::Rng) -> (f64, f64, f64) {
    let n = p.old.len();
    let estimate = |idx: &mut dyn Iterator<Item = usize>| -> f64 {
        if stat == "p50" {
            let mut r: Vec<f64> = idx.map(|i| p.new[i] / p.old[i]).collect();
            r.sort_by(f64::total_cmp);
            percentile(&r, 50.0)
        } else {
            let (mut o, mut w): (Vec<f64>, Vec<f64>) = idx.map(|i| (p.old[i], p.new[i])).unzip();
            o.sort_by(f64::total_cmp);
            w.sort_by(f64::total_cmp);
            percentile(&w, 95.0) / percentile(&o, 95.0)
        }
    };
    let point = estimate(&mut (0..n));
    let mut boot: Vec<f64> = (0..RESAMPLES)
        .map(|_| estimate(&mut (0..n).map(|_| rng.gen_range(0..n))))
        .collect();
    boot.sort_by(f64::total_cmp);
    let tail = (1.0 - level) / 2.0 * 100.0;
    (
        point,
        percentile(&boot, tail),
        percentile(&boot, 100.0 - tail),
    )
}

/// "faster by x%, interval y to z", "slower by ...", or "no difference
/// shown" when the interval holds 1.
fn verdict(ratio: f64, lo: f64, hi: f64) -> String {
    let pct = |r: f64| (r - 1.0).abs() * 100.0;
    if hi < 1.0 {
        format!(
            "faster by {:.1}%, interval {:.1} to {:.1}%",
            pct(ratio),
            pct(hi),
            pct(lo)
        )
    } else if lo > 1.0 {
        format!(
            "slower by {:.1}%, interval {:.1} to {:.1}%",
            pct(ratio),
            pct(lo),
            pct(hi)
        )
    } else {
        "no difference shown".to_string()
    }
}

/// The open file descriptors of a process.
fn fds(pid: u32) -> Result<f64> {
    Ok(std::fs::read_dir(format!("/proc/{pid}/fd"))?.count() as f64)
}

/// One side of the A/B: a daemon on its own copy of the fixture.
struct Side {
    mp: PathBuf,
    paths: Paths,
    daemon: Daemon,
    wire: Wire,
    fds: f64,
    /// The `perfbench` whose TUI driver runs this side's TUI: this one,
    /// unless `--old-tui` names the old side's.
    tui: PathBuf,
    /// Whether this side's `mp` predates the nested commands of 0.14.
    flat: bool,
}

impl Side {
    fn start(mp: &Path, source: &Path, root: &Path) -> Result<Side> {
        let paths = prepare(source, root)?;
        let (daemon, wire) = start(mp, &paths)?;
        let fds = fds(daemon.child.id())?;
        Ok(Side {
            mp: mp.to_path_buf(),
            paths,
            daemon,
            wire,
            fds,
            tui: std::env::current_exe()?,
            flat: flat_commands(mp),
        })
    }
}

/// The row [`user_writes`] stars and the row it moves, `Bulk` rows of every
/// fixture scale that no other case reads.
const FLAGGED_ROW: &str = "Bulk/3";
const MOVED_ROW: &str = "Bulk/5";

/// How long a watcher of [`user_writes`] hears nothing before its events of
/// one round are all in; the round's timed calls are behind it.
const WRITE_EVENTS_QUIET: Duration = Duration::from_millis(20);

/// What a user write costs with another client listening (D3b): per round,
/// one `message.set_flag` toggle of [`FLAGGED_ROW`] and one `message.move` of
/// [`MOVED_ROW`] between `Bulk` and the Archive, both queued (`settle:
/// false`, the TUI's and the desktop's call), on each side in alternating
/// order. Each side has a second, bootstrapped connection that hears the
/// events, as an open client would, read between rounds so the daemon never
/// waits on a full socket. The rounds are even, so the moved row ends back
/// in `Bulk` (under a new id: a move gives the row a placeholder uid) and
/// the starred one unstarred.
fn user_writes(sides: &mut [Side; 2]) -> Result<Vec<Paired>> {
    let mut watchers = Vec::with_capacity(2);
    for side in sides.iter() {
        let mut watcher = Wire::open(&side.paths.socket(), &side.paths)?;
        if let Err(e) = watcher.call("state.bootstrap", json!({}))?.result {
            bail!("state.bootstrap refused: {e}");
        }
        watchers.push(watcher);
    }
    // The moved row's selector on each side, from the last move's answer: a
    // move gives the row a placeholder uid, so its `<mailbox>/<uid>` id no
    // longer names it.
    let mut moving: [Option<String>; 2] = [None, None];
    let write = |side: &mut Side, method: &str, params: Value| -> Result<(f64, Value)> {
        let answer = side.wire.call(method, params)?;
        match answer.result {
            Ok(result) => Ok((ms(answer.elapsed), result)),
            Err(e) => bail!("{method} refused: {e}"),
        }
    };
    let mut flag = Paired::new("write.message.set_flag.latency");
    let mut moved = Paired::new("write.message.move.latency");
    // Two warm rounds, then the timed ones; all even, see above.
    let rounds = 2 + WARM_RUNS + WARM_RUNS % 2;
    for round in 0..rounds {
        let flagged = round % 2 == 0;
        let destination = if round % 2 == 0 { "archive" } else { "Bulk" };
        let mut took = [[0.0; 2]; 2];
        let order = if round % 2 == 0 { [0, 1] } else { [1, 0] };
        for at in order {
            let side = &mut sides[at];
            let (t, _) = write(
                side,
                "message.set_flag",
                json!({"account": "alpha", "id": FLAGGED_ROW, "flagged": flagged, "settle": false}),
            )?;
            took[at][0] = t;
            let mut params =
                json!({"account": "alpha", "destination": destination, "settle": false});
            match &moving[at] {
                Some(selector) => params["selector"] = json!(selector),
                None => params["id"] = json!(MOVED_ROW),
            }
            let (t, result) = write(side, "message.move", params)?;
            took[at][1] = t;
            let selector = result["moved_to"]["selector"]
                .as_str()
                .ok_or_else(|| anyhow!("message.move answered no moved_to.selector: {result}"))?;
            moving[at] = Some(selector.to_string());
        }
        for watcher in &mut watchers {
            watcher.events_until_quiet(WRITE_EVENTS_QUIET)?;
        }
        if round >= 2 {
            flag.push(took[0][0], took[1][0]);
            moved.push(took[0][1], took[1][1]);
        }
    }
    Ok(vec![flag, moved])
}

/// TUI driver passes per side in [`ab`], in alternating order; each gives
/// every move, burst and draw of the pass as a sample, paired by position
/// with the other side's pass of the same turn.
const TUI_AB_PASSES: usize = 6;

/// One pass of the TUI driver at `exe` on the daemon of `paths`: its timing
/// samples by metric name.
fn tui_samples(exe: &Path, paths: &Paths, daemon_pid: u32) -> Result<BTreeMap<String, Vec<f64>>> {
    let text = tui_driver(exe, paths, daemon_pid, &["--samples"])?;
    let line = text
        .lines()
        .rev()
        .find(|l| l.starts_with("{\"samples\""))
        .ok_or_else(|| anyhow!("the TUI driver at {} printed no samples", exe.display()))?;
    #[derive(Deserialize)]
    struct Samples {
        samples: BTreeMap<String, Vec<f64>>,
    }
    Ok(serde_json::from_str::<Samples>(line)?.samples)
}

/// Run `f` on both sides, old first on even `turn`s and new first on odd
/// ones, and return (old, new).
fn both<T>(
    turn: usize,
    sides: &mut [Side; 2],
    mut f: impl FnMut(&mut Side) -> Result<T>,
) -> Result<(T, T)> {
    let [old, new] = sides;
    if turn.is_multiple_of(2) {
        let a = f(old)?;
        Ok((a, f(new)?))
    } else {
        let b = f(new)?;
        Ok((f(old)?, b))
    }
}

/// [`READERS`] connections reading at once, [`READER_CALLS`] calls each,
/// alternating the two reads of [`writer_reads`]: every call's latency.
fn readers(paths: &Paths) -> Result<Vec<f64>> {
    let threads: Vec<_> = (0..READERS)
        .map(|t| {
            let paths = paths.clone();
            std::thread::spawn(move || -> Result<Vec<f64>> {
                let mut wire = Wire::open(&paths.socket(), &paths)?;
                let reads = writer_reads();
                let mut took = Vec::with_capacity(READER_CALLS);
                for i in 0..READER_CALLS {
                    let (label, method, params) = &reads[(t + i) % reads.len()];
                    let a = wire.call(method, params.clone())?;
                    if let Err(e) = a.result {
                        bail!("{label} refused: {e}");
                    }
                    took.push(ms(a.elapsed));
                }
                Ok(took)
            })
        })
        .collect();
    let mut all = Vec::new();
    for t in threads {
        all.extend(t.join().map_err(|_| anyhow!("a reader panicked"))??);
    }
    Ok(all)
}

/// Every daemon method, CLI command, read under a writer and parallel read
/// of [`run`], timed on two daemons at once (`old` and `new`, each on its
/// own copy of the fixture) in alternating pairs, and reported as the ratio
/// new/old with a bootstrap interval. The intervals of one run hold
/// together at 95% (each at 1 - 0.05/k for k intervals), so a run of a
/// binary against itself shows no difference anywhere 19 times in 20.
fn ab(
    old: &Path,
    new: &Path,
    fixtures: &Path,
    work: &Path,
    out: &Path,
    scales: &[String],
    old_tui: Option<&Path>,
) -> Result<()> {
    use rand::SeedableRng;
    let began = Instant::now();
    let mut found: Vec<(String, Vec<Paired>, [f64; 2])> = Vec::new();
    for scale in scales {
        let source = fixtures.join(scale);
        if !source.join("config").join("config.toml").exists() {
            bail!("no fixture at {}", source.display());
        }
        let phase = |label: &str| {
            let at = began.elapsed().as_secs_f64();
            eprintln!("[perfbench ab] {at:>6.1}s {scale}: {label}");
        };
        phase("mirror the fixture twice, start both daemons");
        let mut sides = [
            Side::start(old, &source, &work.join(scale))?,
            Side::start(new, &source, &work.join(format!("{scale}-b")))?,
        ];
        let mut paired = Vec::new();

        phase("daemon methods");
        // A method the old daemon does not have yet cannot be paired: the
        // case is left out of both sides and named, so an A/B against a
        // tree from before the method still times every method both know.
        let mut known = Vec::new();
        for case in method_cases() {
            let answer = sides[0].wire.call(case.method, case.params.clone())?;
            match answer.result {
                Err(e) if e.get("code").and_then(Value::as_i64) == Some(-32601) => {
                    eprintln!(
                        "[perfbench ab] {scale}: {} left out, the old daemon does not have {}",
                        case.label, case.method
                    );
                }
                _ => known.push(case.label),
            }
        }
        let paired_cases = || {
            method_cases()
                .into_iter()
                .filter(|c| known.contains(&c.label))
                .collect::<Vec<_>>()
        };
        let mut cases = [paired_cases(), paired_cases()];
        let mut runs = Vec::new();
        for i in 0..cases[0].len() {
            let [a, b] = &mut cases;
            let (wa, _) = a[i].hit(&mut sides[0].wire)?;
            let (wb, _) = b[i].hit(&mut sides[1].wire)?;
            let n = runs_for(wa.max(wb));
            (a[i].runs, b[i].runs) = (n, n);
            runs.push(n);
        }
        let mut latency: Vec<Paired> = cases[0]
            .iter()
            .map(|c| Paired::new(format!("daemon.{}.latency", c.label)))
            .collect();
        let mut ttfc: Vec<Paired> = cases[0]
            .iter()
            .map(|c| Paired::new(format!("daemon.{}.ttfc", c.label)))
            .collect();
        let rounds = runs.iter().copied().max().unwrap_or(0);
        for round in 0..rounds {
            for i in 0..runs.len() {
                if !cases[0][i].runs_in(round, rounds) {
                    continue;
                }
                let [ca, cb] = &mut cases;
                let (ca, cb) = (&mut ca[i], &mut cb[i]);
                let [sa, sb] = &mut sides;
                let ((ta, fa), (tb, fb)) = if (round + i) % 2 == 0 {
                    let a = ca.hit(&mut sa.wire)?;
                    (a, cb.hit(&mut sb.wire)?)
                } else {
                    let b = cb.hit(&mut sb.wire)?;
                    (ca.hit(&mut sa.wire)?, b)
                };
                latency[i].push(ta, tb);
                if let (Some(fa), Some(fb)) = (fa, fb) {
                    ttfc[i].push(fa, fb);
                }
            }
        }
        paired.extend(latency);
        paired.extend(ttfc.into_iter().filter(|p| !p.old.is_empty()));

        phase("user writes, a watcher attached");
        paired.extend(user_writes(&mut sides)?);

        phase("cli");
        let commands = cli_commands();
        let mut wall: Vec<Paired> = commands
            .iter()
            .map(|(label, _)| Paired::new(format!("cli.{label}.wall")))
            .collect();
        for (_, args) in &commands {
            for side in &sides {
                invoke(&side.mp, &side.paths, &spelled_for(args, side.flat), true)?;
            }
        }
        for run in 0..CLI_RUNS {
            for (i, (_, args)) in commands.iter().enumerate() {
                let (a, b) = both(run + i, &mut sides, |s| {
                    invoke(&s.mp, &s.paths, &spelled_for(args, s.flat), false).map(ms)
                })?;
                wall[i].push(a, b);
            }
        }
        paired.extend(wall);

        if let Some(old_tui) = old_tui {
            phase("tui");
            sides[0].tui = old_tui.to_path_buf();
            let mut tui: Vec<Paired> = Vec::new();
            for pass in 0..TUI_AB_PASSES {
                let (a, b) = both(pass, &mut sides, |s| {
                    tui_samples(&s.tui, &s.paths, s.daemon.child.id())
                })?;
                for (name, olds) in &a {
                    let Some(news) = b.get(name) else {
                        bail!("the new TUI driver gave no {name} samples");
                    };
                    let at = match tui.iter().position(|p| &p.name == name) {
                        Some(at) => at,
                        None => {
                            tui.push(Paired::new(name.clone()));
                            tui.len() - 1
                        }
                    };
                    for (o, n) in olds.iter().zip(news) {
                        tui[at].push(*o, *n);
                    }
                }
            }
            paired.extend(tui);
        }

        phase("parallel readers");
        let (mut p50, mut p95) = (
            Paired::new(format!("readers{READERS}.p50")),
            Paired::new(format!("readers{READERS}.p95")),
        );
        for round in 0..READER_ROUNDS {
            let (a, b) = both(round, &mut sides, |s| readers(&s.paths))?;
            let stat = |mut v: Vec<f64>, q: f64| {
                v.sort_by(f64::total_cmp);
                percentile(&v, q)
            };
            p50.push(stat(a.clone(), 50.0), stat(b.clone(), 50.0));
            p95.push(stat(a, 95.0), stat(b, 95.0));
        }
        paired.extend([p50, p95]);

        phase("reads under a writer");
        let ingest = [
            Ingest::start(&sides[0].paths)?,
            Ingest::start(&sides[1].paths)?,
        ];
        let reads = writer_reads();
        let mut under: Vec<Paired> = reads
            .iter()
            .map(|(label, _, _)| Paired::new(format!("writer.{label}.latency")))
            .collect();
        for round in 0..WARM_RUNS {
            for (i, (label, method, params)) in reads.iter().enumerate() {
                let (a, b) = both(round + i, &mut sides, |s| {
                    let a = s.wire.call(method, params.clone())?;
                    if let Err(e) = a.result {
                        bail!("{label} under a writer refused: {e}");
                    }
                    Ok(ms(a.elapsed))
                })?;
                under[i].push(a, b);
            }
        }
        for i in ingest {
            i.finish()?;
        }
        paired.extend(under);

        let mut fd_delta = [0.0; 2];
        for (delta, side) in fd_delta.iter_mut().zip(&sides) {
            *delta = fds(side.daemon.child.id())? - side.fds;
        }
        for side in sides {
            drop(side.wire);
            side.daemon.stop()?;
        }
        found.push((scale.clone(), paired, fd_delta));
    }

    // Every interval of the run together at 95%.
    let k: usize = found.iter().map(|(_, p, _)| 2 * p.len()).sum();
    let level = 1.0 - 0.05 / k.max(1) as f64;
    let mut rng = rand::rngs::StdRng::seed_from_u64(0x5eed);
    let mut rows = Vec::new();
    for (scale, paired, _) in &found {
        for p in paired {
            for stat in ["p50", "p95"] {
                let q = if stat == "p50" { 50.0 } else { 95.0 };
                let sorted = |v: &[f64]| {
                    let mut v = v.to_vec();
                    v.sort_by(f64::total_cmp);
                    percentile(&v, q)
                };
                let (ratio, lo, hi) = ratio_interval(p, stat, level, &mut rng);
                rows.push(AbRow {
                    name: p.name.clone(),
                    scale: scale.clone(),
                    stat,
                    unit: "ms",
                    n: p.old.len(),
                    old: round(sorted(&p.old)),
                    new: round(sorted(&p.new)),
                    ratio: round(ratio),
                    lo: round(lo),
                    hi: round(hi),
                    verdict: verdict(ratio, lo, hi),
                });
            }
        }
    }
    let shown = rows
        .iter()
        .filter(|r| r.verdict != "no difference shown")
        .count();
    println!(
        "{:<44} {:>5} {:>4} {:>10} {:>10} {:>7}  verdict",
        "metric", "scale", "stat", "old", "new", "ratio"
    );
    for r in &rows {
        println!(
            "{:<44} {:>5} {:>4} {:>10.3} {:>10.3} {:>7.3}  {}",
            r.name, r.scale, r.stat, r.old, r.new, r.ratio, r.verdict
        );
    }
    let fd_deltas: Vec<Value> = found
        .iter()
        .map(|(scale, _, [o, n])| json!({"scale": scale, "old": o, "new": n}))
        .collect();
    for d in &fd_deltas {
        println!(
            "daemon fds opened over the run, {}: old {}, new {}",
            d["scale"], d["old"], d["new"]
        );
    }
    println!(
        "{shown} of {} intervals show a difference (each at {:.4}%, together at 95%)",
        rows.len(),
        level * 100.0
    );
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let meta = json!({
        "timestamp": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "old": old, "new": new, "old_tui": old_tui, "scales": scales, "level": level,
        "resamples": RESAMPLES,
        "duration_s": round(began.elapsed().as_secs_f64()),
    });
    std::fs::write(
        out,
        serde_json::to_vec_pretty(&json!({"meta": meta, "rows": rows, "fd_delta": fd_deltas}))?,
    )?;
    eprintln!("[perfbench ab] {} rows in {}", rows.len(), out.display());
    Ok(())
}

// ---------------------------------------------------------------------------
// Compare
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct ResultFile {
    metrics: Vec<Metric>,
}

/// The change from `old` to `new` in percent: infinite from zero to anything
/// else, -100 to zero, and NaN only when a side has no headline.
fn change(old: Option<f64>, new: Option<f64>) -> f64 {
    match (old, new) {
        (Some(o), Some(n)) if o == n => 0.0,
        (Some(0.0), Some(n)) => f64::INFINITY.copysign(n),
        (Some(o), Some(n)) => (n - o) / o.abs() * 100.0,
        _ => f64::NAN,
    }
}

/// Before, after and the change of every metric both files hold, the largest
/// change first; `noisy` metrics are marked and never counted as moved.
fn compare(before: &Path, after: &Path, threshold: f64, noisy: Option<&Path>) -> Result<()> {
    let noisy = read_noisy(noisy)?;
    let read = |p: &Path| -> Result<ResultFile> {
        let bytes = std::fs::read(p).with_context(|| format!("reading {}", p.display()))?;
        Ok(serde_json::from_slice(&bytes)?)
    };
    let (a, b) = (read(before)?, read(after)?);
    let mut olds: BTreeMap<(String, String), Metric> = a
        .metrics
        .into_iter()
        .map(|m| ((m.name.clone(), m.scale.clone()), m))
        .collect();
    let mut rows = Vec::new();
    let mut only_after = Vec::new();
    for new in b.metrics {
        match olds.remove(&(new.name.clone(), new.scale.clone())) {
            Some(old) => rows.push((old, new)),
            None => only_after.push(new),
        }
    }
    // How much slower the machine itself ran for the second file, per phase
    // and scale: the ratio of the calibration p50s. It is a warning only:
    // the daemon runs on other cores than the calibration, so dividing by it
    // made the spread between baseline runs larger, not smaller.
    let is_calib = |m: &Metric| m.name.starts_with(CALIB);
    let change = |old: &Metric, new: &Metric| change(old.headline(), new.headline());
    let mut unsteady = false;
    for (old, new) in rows.iter().filter(|(o, _)| is_calib(o)) {
        let c = change(old, new);
        unsteady |= c.abs() > threshold;
        println!(
            "calibration {} {}: the machine ran {c:+.1}% for the second file",
            &old.name[CALIB.len()..],
            old.scale
        );
    }
    if unsteady {
        println!(
            "warning: a calibration moved by more than {threshold}%, so the machine was under a different load; re-run before trusting a time"
        );
    }
    rows.sort_by(|x, y| {
        let (cx, cy) = (change(&x.0, &x.1).abs(), change(&y.0, &y.1).abs());
        cy.total_cmp(&cx).then_with(|| x.0.name.cmp(&y.0.name))
    });
    let fmt = |v: Option<f64>| v.map_or_else(|| "-".to_string(), |v| format!("{v:.3}"));
    let width = rows
        .iter()
        .map(|(o, _)| o.name.len())
        .max()
        .unwrap_or(6)
        .max(6);
    println!(
        "{:<width$}  {:>5}  {:>9}  {:>12}  {:>12}  {:>8}  {:>12}  {:>12}  flag",
        "metric", "scale", "unit", "before", "after", "change", "p95 before", "p95 after"
    );
    let mut moved = 0;
    for (old, new) in &rows {
        let c = change(old, new);
        let flag = if is_calib(old) {
            "calibration"
        } else if c.is_infinite() || c == -100.0 {
            // Work that appeared or vanished is news even on a noisy metric.
            moved += 1;
            "MOVED"
        } else if old.noisy || new.noisy || is_noisy(&noisy, new) {
            "noisy"
        } else if c.abs() > threshold {
            moved += 1;
            "MOVED"
        } else {
            ""
        };
        let pct = if c.is_nan() {
            "-".to_string()
        } else if c.is_infinite() {
            "from 0".to_string()
        } else {
            format!("{c:+.1}%")
        };
        println!(
            "{:<width$}  {:>5}  {:>9}  {:>12}  {:>12}  {:>8}  {:>12}  {:>12}  {flag}",
            old.name,
            old.scale,
            old.unit,
            fmt(old.headline()),
            fmt(new.headline()),
            pct,
            fmt(old.p95),
            fmt(new.p95),
        );
    }
    for m in only_after {
        println!(
            "{:<width$}  {:>5}  only in {}",
            m.name,
            m.scale,
            after.display()
        );
    }
    for ((name, scale), _) in olds {
        println!("{name:<width$}  {scale:>5}  only in {}", before.display());
    }
    println!(
        "\n{} metrics compared, {moved} moved by more than {threshold}% (noisy ones excluded)",
        rows.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A count that leaves zero is an infinite change, sorted first and never
    /// hidden as NaN; one that reaches zero is -100%.
    #[test]
    fn a_change_from_or_to_zero_is_never_lost() {
        assert_eq!(change(Some(0.0), Some(3.0)), f64::INFINITY);
        assert_eq!(change(Some(0.0), Some(-3.0)), f64::NEG_INFINITY);
        assert_eq!(change(Some(4.0), Some(0.0)), -100.0);
        assert_eq!(change(Some(0.0), Some(0.0)), 0.0);
        assert_eq!(change(Some(4.0), Some(5.0)), 25.0);
        assert!(change(None, Some(5.0)).is_nan());
    }

    /// The paired interval finds a 20% slowdown in noisy samples, and finds
    /// none when both sides draw from the same noise.
    #[test]
    fn the_ratio_interval_finds_a_slowdown_and_only_that() {
        use rand::{Rng, SeedableRng};
        let mut rng = rand::rngs::StdRng::seed_from_u64(7);
        let (mut same, mut slower) = (Paired::new("same"), Paired::new("slower"));
        for _ in 0..50 {
            let load = rng.gen_range(1.0..3.0);
            let draw = |rng: &mut rand::rngs::StdRng| 10.0 * load * rng.gen_range(0.9..1.1);
            let (a, b, c) = (draw(&mut rng), draw(&mut rng), draw(&mut rng));
            same.push(a, b);
            slower.push(a, 1.2 * c);
        }
        let level = 1.0 - 0.05 / 4.0;
        for stat in ["p50", "p95"] {
            let (_, lo, hi) = ratio_interval(&same, stat, level, &mut rng);
            assert!(lo < 1.0 && hi > 1.0, "same {stat}: {lo} to {hi}");
            let (ratio, lo, hi) = ratio_interval(&slower, stat, level, &mut rng);
            assert!(lo > 1.0, "slower {stat}: {lo} to {hi}");
            assert!(verdict(ratio, lo, hi).starts_with("slower by"));
        }
    }

    /// `sync_file` leaves `dst` equal to `src` whatever it held before:
    /// missing, longer, shorter, or different in one chunk only.
    #[test]
    fn sync_file_makes_an_exact_copy() {
        let dir = tempfile::tempdir().unwrap();
        let (src, dst) = (dir.path().join("src"), dir.path().join("dst"));
        let body: Vec<u8> = (0..(3 << 20) + 12_345).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src, &body).unwrap();

        sync_file(&src, &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), body, "missing dst");

        let mut longer = body.clone();
        longer[(1 << 20) + 7] ^= 0xFF;
        longer.extend_from_slice(&[9; 5_000_000]);
        std::fs::write(&dst, &longer).unwrap();
        sync_file(&src, &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), body, "longer dst");

        std::fs::write(&dst, &body[..1000]).unwrap();
        sync_file(&src, &dst).unwrap();
        assert_eq!(std::fs::read(&dst).unwrap(), body, "shorter dst");
    }
}
