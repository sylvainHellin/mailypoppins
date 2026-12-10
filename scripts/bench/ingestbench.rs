//! Wall time of ingesting new messages the way a sync pass does: batches of
//! 20 whose blob files are staged together, then each message's row in its
//! own transaction, `clear_ingest_failure` after each, into a store that
//! already holds `--rows` messages.
//!
//!   ingestbench --dir D [--blobs B] [--rows 1000] [--messages 200]
//!   ingestbench --dir D --large MIB [--messages 20] [--stage-bytes N]
//!
//! The second form ingests one batch of large messages a stage of at most
//! `N` raw bytes at a time (`ingest::STAGE_BYTES` by default; 0 parses one
//! message at a time, a huge `N` the whole batch at once) and prints the
//! process's peak resident set.
//!
//! Prints one line of `key=value` pairs: the milliseconds per message, the
//! share the per-message `COMMIT` statements take (SQLite profile events),
//! the blob files the run left per message, and what a write that finds its
//! blob stored costs in microseconds per blob, beside the hash and the stat
//! it is made of or replaced, and the bytes such a hit reads per blob when
//! every message is staged again for a second mailbox.
use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::CStr;
use std::os::raw::{c_int, c_uint, c_void};
use std::path::{Path, PathBuf};
use std::time::Instant;

use mailypoppins::ingest::{
    clear_ingest_failure, ingest_listed_staged, stage_blobs, stage_ranges, IngestInput,
    RebindPolicy, STAGE_BYTES,
};
use mailypoppins::parse::{parse_rfc822_to_fetched_email, AttachmentData, FetchedEmail};
use mailypoppins::store::{BlobHash, BlobStore, Store};
use mailypoppins::types::MessageFlags;
use rusqlite::ffi;

/// The batch the IMAP backend hands the engine (`BODY_CHUNK_SIZE`).
const BATCH: usize = 20;

thread_local! {
    static COMMIT_NS: RefCell<u64> = const { RefCell::new(0) };
}

unsafe extern "C" fn profile(
    mask: c_uint,
    _: *mut c_void,
    p: *mut c_void,
    x: *mut c_void,
) -> c_int {
    if mask == ffi::SQLITE_TRACE_PROFILE as c_uint {
        let sql = unsafe { CStr::from_ptr(ffi::sqlite3_sql(p as *mut ffi::sqlite3_stmt)) };
        if sql.to_bytes().starts_with(b"COMMIT") {
            let ns = unsafe { *(x as *const i64) } as u64;
            COMMIT_NS.with(|c| *c.borrow_mut() += ns);
        }
    }
    0
}

fn arg(name: &str, default: Option<&str>) -> String {
    let args: Vec<String> = std::env::args().collect();
    match args.iter().position(|a| a == name) {
        Some(i) => args[i + 1].clone(),
        None => default
            .unwrap_or_else(|| panic!("{name} is required"))
            .to_string(),
    }
}

/// Message `k`: a 2 kB body, its HTML, a 20 kB attachment and raw bytes, so
/// three blob files (the HTML is kept only when there are no raw bytes).
fn email(k: i64) -> (FetchedEmail, Vec<u8>) {
    let body: String = (0..300)
        .map(|i| format!("word{} ", (i * 7919 + k) % 5000))
        .collect();
    let raw = format!(
        "Message-ID: <bench-{k}@x>\r\nIn-Reply-To: <fill-{}@x>\r\nSubject: x\r\n\r\n{body}\r\n",
        k + 1
    )
    .into_bytes();
    let email = FetchedEmail {
        from: format!("sender{}@example.com", k % 50),
        to: "me@example.com".into(),
        cc: None,
        reply_to: None,
        bcc: None,
        subject: format!("Subject {k} about things"),
        date: "Mon, 01 Jan 2024 12:00:00 +0000".into(),
        body_text: body.clone(),
        html_body: Some(format!("<html><body><p>{body}</p></body></html>")),
        has_attachments: true,
        server_has_attachments: None,
        message_id: Some(format!("<bench-{k}@x>")),
        attachments: vec![AttachmentData {
            filename: "a.pdf".into(),
            content: format!("%PDF {k} ").repeat(2500).into_bytes(),
            content_id: None,
        }],
        flags: MessageFlags::default(),
        calendar_ics: None,
        event: None,
    };
    (email, raw)
}

fn count_files(root: &Path) -> usize {
    walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .count()
}

/// One batch, as the sync engine ingests it: the blob files of the whole
/// batch staged together, then each message's row in its own transaction.
fn ingest_batch(
    store: &Store,
    blobs: &BlobStore,
    batch: &[(i64, &FetchedEmail, &[u8])],
    listed: &mut HashSet<i64>,
) {
    let inputs: Vec<IngestInput<'_>> = batch
        .iter()
        .map(|&(uid, email, raw)| IngestInput {
            account: "acct",
            mailbox: "Bulk",
            uid,
            email,
            raw: Some(raw),
        })
        .collect();
    for staged in stage_blobs(blobs, &inputs) {
        let staged = staged.unwrap();
        let uid = staged.uid();
        ingest_listed_staged(
            store,
            blobs,
            staged,
            &RebindPolicy::UnlessListed(listed),
            None,
            &|_| false,
        )
        .unwrap();
        listed.insert(uid);
        clear_ingest_failure(store, "acct", "Bulk", uid);
    }
}

/// Raw message `k` carrying a base64 attachment of `mib` MiB, as a large
/// mail arrives over IMAP.
fn large_raw(k: i64, mib: usize) -> Vec<u8> {
    let line = format!("{}\r\n", "QUJD".repeat(19));
    let lines = (mib << 20) * 4 / 3 / line.len();
    format!(
        "Message-ID: <large-{k}@x>\r\nSubject: large {k}\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"b\"\r\n\r\n\
         --b\r\nContent-Type: text/plain\r\n\r\nlarge body {k}\r\n\
         --b\r\nContent-Type: application/octet-stream\r\nContent-Transfer-Encoding: base64\r\n\
         Content-Disposition: attachment; filename=\"large-{k}.bin\"\r\n\r\n\
         {k:076}\r\n{}--b--\r\n",
        line.repeat(lines)
    )
    .into_bytes()
}

/// The process's peak resident set (`VmHWM`), in MiB.
fn peak_rss_mib() -> f64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    status
        .lines()
        .find_map(|l| l.strip_prefix("VmHWM:"))
        .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<f64>().ok())
        .map_or(f64::NAN, |kb| kb / 1024.0)
}

/// `--large MIB`: one batch of `--messages` raw messages, each with an
/// attachment of MIB MiB, held whole as the engine holds a fetched batch,
/// parsed and ingested the way the engine does; prints the peak RSS.
fn large_batch(store: &Store, blobs: &BlobStore, messages: i64, mib: usize) {
    let raws: Vec<Vec<u8>> = (0..messages).map(|k| large_raw(k, mib)).collect();
    let mut listed = HashSet::new();
    let start = Instant::now();
    let budget: usize = arg("--stage-bytes", Some(&STAGE_BYTES.to_string()))
        .parse()
        .unwrap();
    for stage in stage_ranges(raws.iter().map(Vec::len), budget) {
        let emails: Vec<FetchedEmail> = raws[stage.clone()]
            .iter()
            .map(|raw| parse_rfc822_to_fetched_email(raw).unwrap())
            .collect();
        let batch: Vec<(i64, &FetchedEmail, &[u8])> = stage
            .zip(&emails)
            .map(|(k, email)| (k as i64 + 1, email, raws[k].as_slice()))
            .collect();
        ingest_batch(store, blobs, &batch, &mut listed);
    }
    println!(
        "large messages={messages} attachment_mib={mib} ms_per_msg={:.1} peak_rss_mib={:.0}",
        start.elapsed().as_secs_f64() * 1e3 / messages as f64,
        peak_rss_mib()
    );
}

/// The cost of a write that finds its blob already stored, against the stat
/// alone that once settled it: microseconds per blob for the write (hash and
/// check), the hash alone, and the stat.
fn dedup_costs(blobs: &BlobStore, emails: &[(FetchedEmail, Vec<u8>)]) -> (f64, f64, f64) {
    let items: Vec<&[u8]> = emails
        .iter()
        .flat_map(|(e, raw)| {
            [
                e.body_text.as_bytes(),
                raw.as_slice(),
                e.attachments[0].content.as_slice(),
            ]
        })
        .collect();
    let per_us = |start: Instant| start.elapsed().as_nanos() as f64 / items.len() as f64 / 1e3;
    let start = Instant::now();
    for bytes in &items {
        blobs.write(bytes).unwrap();
    }
    let write = per_us(start);
    let start = Instant::now();
    let hashes: Vec<BlobHash> = items.iter().map(|bytes| BlobHash::of(bytes)).collect();
    let hash = per_us(start);
    let start = Instant::now();
    assert!(hashes.iter().all(|h| blobs.path_for(h).is_file()));
    (write, hash, per_us(start))
}

/// The process's `rchar` (`/proc/self/io`, every thread's `read` calls, the
/// blob writers' included) and the length of the counter's own text, which
/// the next count includes.
fn process_rchar() -> (u64, u64) {
    use std::io::Read;
    let mut text = [0u8; 4096];
    let n = std::fs::File::open("/proc/self/io")
        .and_then(|mut file| file.read(&mut text))
        .unwrap_or(0);
    let rchar = std::str::from_utf8(&text[..n])
        .unwrap_or("")
        .lines()
        .find_map(|l| l.strip_prefix("rchar:"))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    (rchar, n as u64)
}

/// The bytes read per blob file when every message is staged again, as an
/// ingest of the same messages into a second mailbox stages them (Gmail's
/// All Mail): every blob is a dedup hit.
fn dedup_read_bytes(blobs: &BlobStore, emails: &[(FetchedEmail, Vec<u8>)]) -> f64 {
    let inputs: Vec<IngestInput<'_>> = emails
        .iter()
        .enumerate()
        .map(|(k, (email, raw))| IngestInput {
            account: "acct",
            mailbox: "All",
            uid: k as i64 + 1,
            email,
            raw: Some(raw),
        })
        .collect();
    let (before, own) = process_rchar();
    let staged: Vec<_> = stage_blobs(blobs, &inputs)
        .into_iter()
        .map(Result::unwrap)
        .collect();
    let (after, _) = process_rchar();
    drop(staged);
    (after - before - own) as f64 / (3 * emails.len()) as f64
}

fn main() {
    let dir = PathBuf::from(arg("--dir", None));
    let blobs_dir = PathBuf::from(arg("--blobs", Some(&dir.join("blobs").to_string_lossy())));
    let rows: i64 = arg("--rows", Some("1000")).parse().unwrap();
    let messages: i64 = arg("--messages", Some("200")).parse().unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let store = Store::open(dir.join("store.sqlite3")).unwrap();
    let blobs = BlobStore::new(&blobs_dir);
    if let Ok(mib) = arg("--large", Some("")).parse::<usize>() {
        large_batch(&store, &blobs, messages, mib);
        return;
    }
    store
        .conn()
        .execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
             INSERT INTO messages (account, mailbox, uid, message_id, thread_id, date_sort)
             SELECT 'acct', 'Bulk', i, '<fill-' || i || '@x>', '<fill-' || i || '@x>',
                    1700000000 + i FROM n",
            [rows],
        )
        .unwrap();
    let emails: Vec<(FetchedEmail, Vec<u8>)> = (0..messages).map(email).collect();
    let mut listed: HashSet<i64> = (1..=rows).collect();
    unsafe {
        ffi::sqlite3_trace_v2(
            store.conn().handle(),
            ffi::SQLITE_TRACE_PROFILE as c_uint,
            Some(profile),
            std::ptr::null_mut(),
        );
    }
    let start = Instant::now();
    for (b, chunk) in emails.chunks(BATCH).enumerate() {
        let batch: Vec<(i64, &FetchedEmail, &[u8])> = chunk
            .iter()
            .enumerate()
            .map(|(i, (e, raw))| (rows + 1 + (b * BATCH + i) as i64, e, raw.as_slice()))
            .collect();
        ingest_batch(&store, &blobs, &batch, &mut listed);
    }
    let total_ns = start.elapsed().as_nanos() as u64;
    unsafe {
        ffi::sqlite3_trace_v2(store.conn().handle(), 0, None, std::ptr::null_mut());
    }
    let commit_ns = COMMIT_NS.with(|c| *c.borrow());
    let per_ms = |ns: u64| ns as f64 / messages as f64 / 1e6;
    let files = count_files(&blobs_dir);
    let (write_us, hash_us, stat_us) = dedup_costs(&blobs, &emails);
    let read_bytes = dedup_read_bytes(&blobs, &emails);
    println!(
        "messages={messages} rows={rows} ms_per_msg={:.2} commit_ms_per_msg={:.2} \
         commit_share={:.1}% blob_files_per_msg={:.2} dedup_write_us={write_us:.1} \
         hash_us={hash_us:.1} stat_us={stat_us:.1} dedup_read_bytes={read_bytes:.0}",
        per_ms(total_ns),
        per_ms(commit_ns),
        100.0 * commit_ns as f64 / total_ns as f64,
        files as f64 / messages as f64,
    );
}
