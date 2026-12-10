//! The performance harness of the optimisation campaign: daemon methods, the
//! CLI and the TUI measured against an isolated daemon on a seeded fixture.
//!
//! `scripts/bench/run.sh` is the entry point: it builds the release `mp` on
//! its own (so no dev-dependency feature reaches the measured binary), builds
//! this example and `mkfixture`, makes the fixtures once, and calls
//! `perfbench run`. What each metric measures is in
//! `docs/baselines/perf-campaign/README.md`.
//!
//! Three subcommands:
//!
//! - `run` copies each fixture to a scratch root, starts `mp daemon run` on it
//!   (never the user's daemon: every path is the copy's), measures, stops it,
//!   and writes one JSON file of `{meta, metrics}`.
//! - `tui` is the in-process TUI driver `run` spawns as a child, so that
//!   `App::new` reads the fixture's configuration from the environment the
//!   way the real TUI does; it prints its metrics as one JSON line.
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
    },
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
        } => tui::main(&socket, count, down, up),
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
        let root = work.join(scale);
        let phase = |label: &str| {
            let at = began.elapsed().as_secs_f64();
            eprintln!("[perfbench] {at:>6.1}s {scale}: {label}");
        };
        let calibrated =
            |of: &str, samples: &[f64]| dist(&format!("{CALIB}{of}"), scale, "ms", samples);
        phase("mirror the fixture");
        // The blob links are made once per fixture: walking the 50k
        // fixture's 66k blob files to check them took minutes whenever
        // other jobs had pushed their inodes out of the cache.
        let linked = root.with_extension("linked");
        let stamp = std::fs::read(source.join(".stamp")).ok();
        let relink = stamp.is_none() || std::fs::read(&linked).ok() != stamp;
        if relink {
            let _ = std::fs::remove_file(&linked);
        }
        mirror_fixture(&source, &root, false, relink)
            .with_context(|| format!("mirroring {}", source.display()))?;
        if let (true, Some(stamp)) = (relink, &stamp) {
            std::fs::write(&linked, stamp)?;
        }
        let paths = Paths::of(&root);
        phase("cold start");
        let mut calib = Vec::new();
        cold_start(mp, &paths, scale, &mut metrics, &mut calib)?;
        metrics.push(calibrated("cold_start", &calib));

        let mut daemon = Daemon::spawn(mp, &paths)?;
        DAEMON_PID.store(daemon.child.id(), Ordering::SeqCst);
        let mut wire = daemon.handshake(Duration::from_secs(60))?;
        for account in ["alpha", "beta"] {
            until_ok(
                &mut wire,
                "mailbox.list",
                &json!({"account": account}),
                OPEN_LIMIT,
            )?;
        }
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
    rows: u64,
    req_bytes: usize,
    resp_bytes: usize,
}

impl Case {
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
            rows: 0,
            req_bytes: 0,
            resp_bytes: 0,
        }
    }

    /// One call: its latency and, streamed, its first chunk, in ms; the
    /// bytes and rows of the last call are the ones reported.
    fn hit(&mut self, wire: &mut Wire) -> Result<(f64, Option<f64>)> {
        let Some(chunk) = self.chunk else {
            let answer = wire.call(self.method, self.params.clone())?;
            if let Err(e) = &answer.result {
                bail!("{}: {} refused: {e}", self.label, self.method);
            }
            (self.req_bytes, self.resp_bytes) = (answer.req_bytes, answer.resp_bytes);
            return Ok((ms(answer.elapsed), None));
        };
        let streamed = wire.stream(self.method, chunk, self.params.clone())?;
        (self.req_bytes, self.resp_bytes) = (streamed.req_bytes, streamed.resp_bytes);
        self.rows = streamed.rows;
        let first = streamed.ttfc.unwrap_or(streamed.elapsed);
        Ok((ms(streamed.elapsed), Some(ms(first))))
    }

    fn push(self, scale: &str, metrics: &mut Vec<Metric>) {
        let name = |what: &str| format!("daemon.{}.{what}", self.label);
        metrics.push(dist(&name("latency"), scale, "ms", &self.latency));
        metrics.push(dist(&name("cpu"), scale, "ms", &self.cpu));
        if self.chunk.is_some() {
            metrics.push(dist(&name("ttfc"), scale, "ms", &self.ttfc));
            metrics.push(value(&name("rows"), scale, "rows", self.rows as f64));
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
    let a = "alpha";
    let bulk = json!({"account": a, "mailbox": "Bulk"});
    let get = |id: &str, body: bool| json!({"account": a, "id": id, "body": body});
    let search = |query: &str| json!({"account": a, "query": query, "limit": 100});
    let list = |limit: u32| json!({"account": a, "mailbox": "Bulk", "limit": limit});
    let mut cases = vec![
        Case::new("state.bootstrap", "state.bootstrap", None, json!({})),
        Case::new("mailbox.list", "mailbox.list", None, json!({"account": a})),
        Case::new("message.list.20", "message.list", None, list(20)),
        Case::new("message.list.200", "message.list", None, list(200)),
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
        ),
        Case::new(
            "message.search.rare",
            "message.search",
            None,
            search("body:zolvertrix"),
        ),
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
    ];
    for case in &mut cases {
        let (warm, _) = case.hit(wire)?;
        case.runs = runs_for(warm);
    }
    let rounds = cases.iter().map(|c| c.runs).max().unwrap_or(0);
    for round in 0..rounds {
        calibrate(calib, 1)?;
        for case in &mut cases {
            if round * case.runs / rounds == (round + 1) * case.runs / rounds {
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
    let commands: Vec<(&str, Vec<&str>)> = vec![
        ("version", vec!["--version"]),
        (
            "list.20",
            vec![
                "list-messages",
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
                "list-messages",
                "-A",
                "alpha",
                "--mailbox",
                "Bulk",
                "-n",
                "5000",
            ],
        ),
        ("list.all_mailboxes", vec!["list-messages", "-A", "alpha"]),
        (
            "search.local",
            vec![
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
                "show",
                "-A",
                "alpha",
                "inbox/<alpha-inbox-42@fixture.invalid>",
            ],
        ),
    ];
    let invoke = |args: &[&str], check: bool| -> Result<Duration> {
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
    };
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

// ---------------------------------------------------------------------------
// Reads under a writer
// ---------------------------------------------------------------------------

/// Warm reads while a thread of this process ingests rows into `alpha/Bulk`
/// through the sync's own [`ingest_message`], the way a sync pass writes.
/// Last in the run, so its extra rows touch no other metric.
fn writer(
    wire: &mut Wire,
    paths: &Paths,
    scale: &str,
    metrics: &mut Vec<Metric>,
    calib: &mut Vec<f64>,
) -> Result<()> {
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
    let measured = Instant::now();
    let reads: [(&str, &str, Value); 2] = [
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
    ];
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
    let rows = written.load(Ordering::SeqCst) as f64;
    let secs = measured.elapsed().as_secs_f64();
    stop.store(true, Ordering::SeqCst);
    handle
        .join()
        .map_err(|_| anyhow!("the writer thread panicked"))??;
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

/// Run the TUI driver as a child on this fixture's environment and take its
/// metrics; `count` routes it through a counting proxy instead of timing it.
fn tui_pass(paths: &Paths, scale: &str, count: bool, metrics: &mut Vec<Metric>) -> Result<()> {
    let mut cmd = Command::new(std::env::current_exe()?);
    cmd.arg("tui").arg("--socket").arg(paths.socket());
    if count {
        cmd.arg("--count");
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    paths.env(&mut cmd);
    cmd.env(
        "PERFBENCH_DAEMON_PID",
        DAEMON_PID.load(Ordering::SeqCst).to_string(),
    );
    let out = cmd.output()?;
    if !out.status.success() {
        bail!("the TUI driver failed ({})", out.status);
    }
    let text = String::from_utf8_lossy(&out.stdout);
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
    use mp_tui::app::{mailbox_key, Action, App, BgResult, Message};
    use mp_tui::queries;
    use mp_tui::session::{Connector, Session};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    /// The socket the session dials: a static because [`Connector`]'s halves
    /// are plain function pointers.
    static SOCKET: OnceLock<PathBuf> = OnceLock::new();

    const WIDTH: u16 = 200;
    const HEIGHT: u16 = 50;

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
        Box::pin(async {
            let socket = SOCKET.get().expect("socket set before the session").clone();
            let info = ClientInfo {
                kind: ClientKind::Tui,
                app_version: env!("CARGO_PKG_VERSION").to_string(),
            };
            match Connection::open_requiring(
                &socket,
                info,
                identity(),
                &["message.list_stream", "message.list_conversations"],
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

    /// Do what the run loop's action executor does for a mailbox load, on
    /// this thread; every other queued action (auto-fetch and the like,
    /// which needs a server) is dropped.
    fn pump(app: &mut App) -> Result<()> {
        while let Some(action) = app.pending_actions.pop_front() {
            let Action::LoadMailbox {
                mailbox_idx,
                generation,
            } = action
            else {
                continue;
            };
            let Some(mb) = app.mailboxes.get(mailbox_idx) else {
                continue;
            };
            let mailbox = mailbox_key(mb);
            let account = app.account_config.name.clone();
            let expanded = app
                .mailbox_lists_conversations(mailbox_idx)
                .then(|| app.expanded_threads());
            let handle = app
                .session
                .as_ref()
                .map(Session::handle)
                .ok_or_else(|| anyhow!("no session"))?;
            let entries = queries::list_mailbox(&handle, &account, &mailbox, expanded.as_deref())?;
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
        Ok(())
    }

    pub fn main(socket: &Path, count: bool, down: usize, up: usize) -> Result<()> {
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

        let session = Session::connect(Connector { open, reopen })?;
        let mut app = App::new();
        app.session = Some(session);
        app.terminal_width = WIDTH;
        app.terminal_height = HEIGHT;
        let mut terminal = Terminal::new(TestBackend::new(WIDTH, HEIGHT))?;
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
                    .unwrap_or_else(|_| vec![0; mailboxes.len()]);
                let _ = tx.send(BgResult::AccountOpened {
                    account_index: i,
                    counts,
                    credentials,
                });
            });
        }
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
            pump(&mut app)?;
            if opened == accounts && !app.emails.is_empty() {
                break;
            }
            if began.elapsed() > Duration::from_secs(120) {
                bail!("the TUI never showed a list ({opened}/{accounts} accounts open)");
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        terminal.draw(|f| mp_tui::ui::view(&mut app, f))?;
        let first_frame = ms(began.elapsed());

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
        pump(&mut app)?;
        terminal.draw(|f| mp_tui::ui::view(&mut app, f))?;
        let open_bulk = ms(t.elapsed());
        let rows = app.emails.len();

        let mut metrics = Vec::new();
        let scale = "?";
        if let Some(proxy) = &proxy {
            let (mut requests, mut bytes) = (Vec::new(), Vec::new());
            for c in std::iter::repeat_n('j', down).chain(std::iter::repeat_n('k', up)) {
                let (r0, b0, _) = proxy.counters.snapshot();
                press(&mut app, c);
                pump(&mut app)?;
                terminal.draw(|f| mp_tui::ui::view(&mut app, f))?;
                // An answer the session has read has crossed the proxy.
                let (r1, b1, _) = proxy.counters.snapshot();
                requests.push((r1 - r0) as f64);
                bytes.push((b1 - b0) as f64);
            }
            metrics.push(dist("tui.requests_per_move", scale, "requests", &requests));
            metrics.push(dist("tui.bytes_per_move", scale, "B", &bytes));
        } else {
            // Per move, the CPU of this process and of the daemon together,
            // with a calibration sample every ten moves and draws.
            let mut cpus = Vec::with_capacity(down + up);
            let mut calib = Vec::new();
            let mut moves = |c: char, n: usize, app: &mut App| -> Result<Vec<f64>> {
                let mut samples = Vec::with_capacity(n);
                for i in 0..n {
                    if i % 10 == 0 {
                        calibrate(&mut calib, 1)?;
                    }
                    let cpu0 = clock_ms(libc::CLOCK_PROCESS_CPUTIME_ID)? + daemon_cpu_ms()?;
                    let t = Instant::now();
                    press(app, c);
                    pump(app)?;
                    terminal.draw(|f| mp_tui::ui::view(app, f))?;
                    samples.push(ms(t.elapsed()));
                    let cpu1 = clock_ms(libc::CLOCK_PROCESS_CPUTIME_ID)? + daemon_cpu_ms()?;
                    cpus.push(cpu1 - cpu0);
                }
                Ok(samples)
            };
            let downs = moves('j', down, &mut app)?;
            let ups = moves('k', up, &mut app)?;
            let (mut draws, mut draw_cpus) = (Vec::new(), Vec::new());
            for i in 0..WARM_RUNS {
                if i % 10 == 0 {
                    calibrate(&mut calib, 1)?;
                }
                let cpu0 = clock_ms(libc::CLOCK_THREAD_CPUTIME_ID)?;
                let t = Instant::now();
                terminal.draw(|f| mp_tui::ui::view(&mut app, f))?;
                draws.push(ms(t.elapsed()));
                draw_cpus.push(clock_ms(libc::CLOCK_THREAD_CPUTIME_ID)? - cpu0);
            }
            metrics.push(dist("tui.move.cpu", scale, "ms", &cpus));
            metrics.push(dist("tui.draw_only.cpu", scale, "ms", &draw_cpus));
            metrics.push(value("tui.first_full_frame", scale, "ms", first_frame));
            metrics.push(value("tui.open_bulk", scale, "ms", open_bulk));
            metrics.push(value("tui.bulk_rows", scale, "rows", rows as f64));
            metrics.push(dist("tui.move_down", scale, "ms", &downs));
            metrics.push(dist("tui.move_up", scale, "ms", &ups));
            metrics.push(dist("tui.draw_only", scale, "ms", &draws));
            metrics.push(dist(&format!("{CALIB}tui"), scale, "ms", &calib));
        }
        if app.list_index + up != down {
            bail!(
                "the cursor is at {} after {down} down and {up} up: a key did not move it",
                app.list_index
            );
        }
        println!("{}", serde_json::to_string(&metrics)?);
        drop(app);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Compare
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct ResultFile {
    metrics: Vec<Metric>,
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
    let change = |old: &Metric, new: &Metric| -> f64 {
        match (old.headline(), new.headline()) {
            (Some(o), Some(n)) if o != 0.0 => (n - o) / o * 100.0,
            (Some(o), Some(n)) if o == n => 0.0,
            _ => f64::NAN,
        }
    };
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
