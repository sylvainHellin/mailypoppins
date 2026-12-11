//! Deterministic offline fixture for the pre-daemon benchmark workloads.
//!
//! Builds a self-contained data root plus the `config.toml` that names its
//! accounts, so the installed `mp` can be pointed at it with two environment
//! variables and nothing else. Every message goes in through the real
//! [`ingest_message`] API, so the rows are the rows a sync writes.
//!
//! Determinism is the whole point: a fixed seed, fixed dates, fixed message
//! ids and a fixed body vocabulary, so two runs into two directories produce
//! byte-identical `mp util dump-mailbox --json` output and a measurement taken
//! today can be compared with one taken after the daemon lands. The command
//! line and the workloads that consume the fixture are documented in
//! `docs/baselines/pre-daemon/workloads.md`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use chrono::{FixedOffset, TimeZone};
use clap::Parser;
use mailypoppins::ingest::{ingest_message, IngestInput};
use mailypoppins::parse::{AttachmentData, FetchedEmail};
use mailypoppins::store::{BlobStore, Store};
use mailypoppins::types::MessageFlags;

/// Seed of the one generator. Changing it changes every body, so it is a
/// deliberate edit that invalidates every recorded measurement.
const SEED: u64 = 0x6D61696C_79706F70;

/// First message date; message `n` of a mailbox is this plus `n` minutes.
const EPOCH: &str = "2026-01-01T09:00:00+01:00";

/// Rare token planted in every [`NEEDLE_EVERY`]th bulk body (or as many as
/// `--needles` asks for), so W7 has a stable hit count.
const NEEDLE: &str = "zolvertrix";

/// Fixed vocabulary the bodies are drawn from.
const WORDS: [&str; 24] = [
    "invoice",
    "schedule",
    "review",
    "tender",
    "concrete",
    "survey",
    "permit",
    "handover",
    "budget",
    "revision",
    "contractor",
    "milestone",
    "sample",
    "defect",
    "warranty",
    "site",
    "drawing",
    "estimate",
    "quantity",
    "steel",
    "insulation",
    "inspection",
    "signature",
    "ledger",
];

#[derive(Parser)]
#[command(about = "Generate the deterministic pre-daemon benchmark fixture")]
struct Args {
    /// Directory to build the fixture in; must not already hold one, since an
    /// existing store is reused rather than replaced.
    #[arg(long)]
    out: PathBuf,
    /// Messages in the large `Bulk` mailbox.
    #[arg(long, default_value_t = 5000)]
    rows: usize,
    /// Size of the one oversized body, in MiB.
    #[arg(long, default_value_t = 10)]
    big_mb: usize,
    /// Thread the `Bulk` mailbox into conversations of
    /// [`THREAD_LENGTH`] messages, each with one reply in `sent`, so the
    /// conversation listing is measured on conversations of several members
    /// as well as on the singleton worst case (#0142). Off, the fixture is
    /// byte for byte the one it always was.
    #[arg(long)]
    threaded: bool,
    /// Give every [`HTML_EVERY`]th message an HTML rendition of its body and
    /// flag every [`FLAGGED_EVERY`]th, so a preview renders HTML and the
    /// listing carries stars, the way a real mailbox does (the performance
    /// campaign's fixture, `scripts/bench/`). Draws nothing from the
    /// generator, so the plain text of every message is the same either way;
    /// off, the fixture is byte for byte the one it always was.
    #[arg(long)]
    rich: bool,
    /// How many `Bulk` bodies carry [`NEEDLE`], spread evenly over the
    /// mailbox, so a rare-term search has the same hit count at every
    /// `--rows` (the performance campaign's fixture). Unset, every
    /// [`NEEDLE_EVERY`]th body carries it, the fixture it always was.
    #[arg(long)]
    needles: Option<usize>,
}

/// Without `--needles`, one `Bulk` body in this many carries [`NEEDLE`].
const NEEDLE_EVERY: usize = 250;

/// Which `Bulk` bodies carry [`NEEDLE`]: every `every`th, the first `cap`.
#[derive(Clone, Copy)]
struct Needles {
    every: usize,
    cap: usize,
}

impl Needles {
    fn of(rows: usize, wanted: Option<usize>) -> Result<Needles> {
        let Some(wanted) = wanted else {
            return Ok(Needles {
                every: NEEDLE_EVERY,
                cap: usize::MAX,
            });
        };
        anyhow::ensure!(
            (1..=rows).contains(&wanted),
            "--needles {wanted} must be between 1 and --rows {rows}"
        );
        Ok(Needles {
            every: rows / wanted,
            cap: wanted,
        })
    }

    fn carries(self, seq: usize) -> bool {
        seq.is_multiple_of(self.every) && seq / self.every <= self.cap
    }

    fn count(self, rows: usize) -> usize {
        (rows / self.every).min(self.cap)
    }
}

/// Under `--rich`, one message in this many carries an HTML body.
const HTML_EVERY: usize = 4;

/// Under `--rich`, one message in this many is flagged.
const FLAGGED_EVERY: usize = 13;

/// How many `Bulk` messages one `--threaded` conversation holds: a root and
/// the replies to it.
const THREAD_LENGTH: usize = 5;

/// The whole generator's randomness: a 64-bit LCG, so the fixture depends on
/// no crate that is not already a dependency and cannot drift with one.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) as u32
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.next() as usize % from.len()]
    }

    fn range(&mut self, lo: usize, hi: usize) -> usize {
        lo + self.next() as usize % (hi - lo)
    }
}

/// One mailbox to fill: its store key and how many messages it gets.
struct Plan {
    account: &'static str,
    mailbox: &'static str,
    count: usize,
}

fn main() -> Result<()> {
    // A `cargo run --example` build has the test sandbox on (PERSO-369).
    mailypoppins::config::use_real_directories();
    let args = Args::parse();
    let needles = Needles::of(args.rows, args.needles)?;
    let started = Instant::now();

    let data = args.out.join("data");
    let config = args.out.join("config");
    fs::create_dir_all(&config).context("creating the config dir")?;
    write_config(&config.join("config.toml"))?;

    // N accounts, M mailboxes, K messages, fixed so the fixture is one artifact
    // rather than a family of them; only `--rows` and `--big-mb` move.
    let plans = [
        Plan {
            account: "alpha",
            mailbox: "inbox",
            count: 200,
        },
        Plan {
            account: "alpha",
            mailbox: "sent",
            count: 50,
        },
        Plan {
            account: "alpha",
            mailbox: "archive",
            count: 100,
        },
        Plan {
            account: "alpha",
            mailbox: "Bulk",
            count: args.rows,
        },
        Plan {
            account: "beta",
            mailbox: "inbox",
            count: 100,
        },
        Plan {
            account: "beta",
            mailbox: "archive",
            count: 50,
        },
    ];

    // One store handle per account, opened in a fixed order.
    let mut stores: BTreeMap<&str, (Store, BlobStore)> = BTreeMap::new();
    let mut rng = Lcg(SEED);
    let mut total = 0usize;
    for plan in &plans {
        use std::collections::btree_map::Entry;
        let entry = match stores.entry(plan.account) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => {
                let dir = data.join("accounts").join(plan.account);
                fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
                let store = Store::open(dir.join("store.sqlite3"))
                    .with_context(|| format!("opening the store of {}", plan.account))?;
                e.insert((store, BlobStore::new(dir.join("blobs"))))
            }
        };
        let (store, blobs) = (&entry.0, &entry.1);
        for n in 0..plan.count {
            let uid = n as i64 + 1;
            let email = message(&mut rng, plan, n, args.rich, needles);
            // A reply carries the headers ingest threads on, and nothing else
            // of an RFC822 message: the body is the parsed one either way.
            let raw = (args.threaded && plan.mailbox == "Bulk" && n % THREAD_LENGTH != 0)
                .then(|| threading_headers(&bulk_root_id(n)));
            ingest_message(
                store,
                blobs,
                &IngestInput {
                    account: plan.account,
                    mailbox: plan.mailbox,
                    uid,
                    email: &email,
                    raw: raw.as_deref(),
                },
            )
            .with_context(|| format!("ingesting {}/{} uid {uid}", plan.account, plan.mailbox))?;
            total += 1;
        }
    }

    // The oversized body, last so its uid does not shift when --rows changes.
    let (store, blobs) = stores.get("alpha").expect("alpha was planned");

    // One `sent` reply per `--threaded` conversation, after every plan so the
    // generator's draws, and with them every other message, are unchanged.
    if args.threaded {
        for n in (0..args.rows).step_by(THREAD_LENGTH) {
            let reply = sent_reply(n);
            ingest_message(
                store,
                blobs,
                &IngestInput {
                    account: "alpha",
                    mailbox: "sent",
                    uid: 100_000 + n as i64,
                    email: &reply,
                    raw: Some(&threading_headers(&bulk_root_id(n))),
                },
            )
            .with_context(|| format!("ingesting the sent reply to Bulk {n}"))?;
            total += 1;
        }
    }
    let big = big_message(args.big_mb);
    ingest_message(
        store,
        blobs,
        &IngestInput {
            account: "alpha",
            mailbox: "inbox",
            uid: 900_001,
            email: &big,
            raw: None,
        },
    )
    .context("ingesting the oversized body")?;
    total += 1;
    drop(stores);

    let elapsed = started.elapsed();
    let bytes = tree_size(&data);
    println!("fixture written to {}", args.out.display());
    println!("  accounts:  2 (alpha, beta)");
    println!("  mailboxes: {}", plans.len());
    println!(
        "  messages:  {total} ({} in alpha/Bulk, 1 body of {} MiB)",
        args.rows, args.big_mb
    );
    println!(
        "  needles:   {} bodies carry '{NEEDLE}'",
        needles.count(args.rows)
    );
    if args.threaded {
        println!(
            "  threaded:  alpha/Bulk in conversations of {THREAD_LENGTH}, one sent reply each"
        );
    }
    if args.rich {
        println!(
            "  rich:      every {HTML_EVERY}th message has an HTML body, every {FLAGGED_EVERY}th is flagged"
        );
    }
    println!("  build:     {:.2} s", elapsed.as_secs_f64());
    println!(
        "  store:     {bytes} bytes ({:.1} MiB)",
        bytes as f64 / (1024.0 * 1024.0)
    );
    println!();
    println!("export MAILYPOPPINS_CONFIG_DIR={}", config.display());
    println!("export MAILYPOPPINS_DATA_DIR={}", data.display());
    Ok(())
}

/// The config the fixture accounts need to be visible to `mp`.
fn write_config(path: &Path) -> Result<()> {
    let toml = r#"# Generated by examples/mkfixture.rs. Offline fixture: no server is ever
# contacted, the hosts below do not resolve.

[[accounts]]
name = "alpha"
default_from = "alpha@fixture.invalid"

[accounts.mailboxes.inbox]
server = "INBOX"

[accounts.mailboxes.sent]
server = "Sent"

[accounts.mailboxes.archive]
server = "Archive"

[[accounts.mailboxes.extra]]
server = "Bulk"

[[accounts]]
name = "beta"
default_from = "beta@fixture.invalid"

[accounts.mailboxes.inbox]
server = "INBOX"

[accounts.mailboxes.archive]
server = "Archive"
"#;
    fs::write(path, toml).with_context(|| format!("writing {}", path.display()))
}

/// One generated message. Everything about it is a function of the plan and
/// the sequence number, so the same call produces the same message forever.
fn message(rng: &mut Lcg, plan: &Plan, n: usize, rich: bool, needles: Needles) -> FetchedEmail {
    let seq = n + 1;
    let subject = format!("{} {} {seq}", title(rng.pick(&WORDS)), rng.pick(&WORDS));
    let mut body = String::new();
    for _ in 0..rng.range(3, 9) {
        for _ in 0..rng.range(8, 24) {
            body.push_str(rng.pick(&WORDS));
            body.push(' ');
        }
        body.push_str("\n\n");
    }
    if plan.mailbox == "Bulk" && needles.carries(seq) {
        body.push_str(NEEDLE);
        body.push('\n');
    }

    let attach = seq.is_multiple_of(17);
    let html_body = (rich && seq.is_multiple_of(HTML_EVERY)).then(|| html_of(&subject, &body));
    let mut flags = MessageFlags::seen(seq.is_multiple_of(3));
    flags.flagged = rich && seq.is_multiple_of(FLAGGED_EVERY);
    FetchedEmail {
        from: format!("Sender {seq} <sender{seq}@fixture.invalid>"),
        to: format!("{}@fixture.invalid", plan.account),
        cc: seq
            .is_multiple_of(11)
            .then(|| "cc@fixture.invalid".to_string()),
        reply_to: None,
        bcc: None,
        subject,
        date: date_of(n),
        body_text: body,
        html_body,
        has_attachments: attach,
        server_has_attachments: None,
        message_id: Some(format!(
            "<{}-{}-{seq}@fixture.invalid>",
            plan.account,
            plan.mailbox.to_lowercase()
        )),
        attachments: if attach {
            vec![AttachmentData {
                filename: format!("attachment-{seq}.txt"),
                content: format!("attachment payload {seq}\n").into_bytes(),
                content_id: None,
            }]
        } else {
            Vec::new()
        },
        flags,
        calendar_ics: None,
        event: None,
    }
}

/// The `--rich` HTML rendition of a plain body: a newsletter-shaped document
/// with a style block, a table and one paragraph per plain paragraph, so the
/// preview's HTML-to-text path has markup to walk.
fn html_of(subject: &str, body: &str) -> String {
    let mut html = format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>{subject}</title>\
         <style>body{{font-family:sans-serif}} td{{padding:4px}} .muted{{color:#888}}</style>\
         </head><body><table width=\"100%\"><tr><td><h1>{subject}</h1></td></tr>"
    );
    for paragraph in body.split("\n\n").filter(|p| !p.trim().is_empty()) {
        html.push_str("<tr><td><p>");
        for (i, word) in paragraph.split_whitespace().enumerate() {
            if i % 7 == 3 {
                html.push_str(&format!(
                    "<a href=\"https://fixture.invalid/{word}\">{word}</a> "
                ));
            } else if i % 5 == 1 {
                html.push_str(&format!("<b>{word}</b> "));
            } else {
                html.push_str(word);
                html.push(' ');
            }
        }
        html.push_str("</p></td></tr>");
    }
    html.push_str("<tr><td class=\"muted\">You receive this because you are on the fixture list.</td></tr></table></body></html>");
    html
}

/// The `Message-ID` of the root of the `--threaded` conversation `Bulk`
/// message `n` belongs to, as [`message`] spells it.
fn bulk_root_id(n: usize) -> String {
    let root = n - n % THREAD_LENGTH + 1;
    format!("<alpha-bulk-{root}@fixture.invalid>")
}

/// A header block naming `parent` as the message answered, which is all ingest
/// reads from the raw bytes to thread a message.
fn threading_headers(parent: &str) -> Vec<u8> {
    format!("In-Reply-To: {parent}\r\nReferences: {parent}\r\n\r\n").into_bytes()
}

/// The `sent` reply to the `--threaded` conversation whose root is `Bulk`
/// message `n`, dated after the conversation's last message.
fn sent_reply(n: usize) -> FetchedEmail {
    let seq = n + 1;
    FetchedEmail {
        from: "Alpha <alpha@fixture.invalid>".to_string(),
        to: format!("sender{seq}@fixture.invalid"),
        cc: None,
        reply_to: None,
        bcc: None,
        subject: format!("Re: Bulk thread {seq}"),
        date: date_of(n + THREAD_LENGTH),
        body_text: "noted, thanks\n".to_string(),
        html_body: None,
        has_attachments: false,
        server_has_attachments: None,
        message_id: Some(format!("<alpha-sent-reply-{seq}@fixture.invalid>")),
        attachments: Vec::new(),
        flags: MessageFlags::seen(true),
        calendar_ics: None,
        event: None,
    }
}

/// The W4 subject: one message whose body blob is `mb` MiB exactly.
fn big_message(mb: usize) -> FetchedEmail {
    let line = "The quick brown fox jumps over the lazy dog. 0123456789 abcdef\n";
    let want = mb * 1024 * 1024;
    let mut body = String::with_capacity(want);
    while body.len() + line.len() <= want {
        body.push_str(line);
    }
    while body.len() < want {
        body.push('.');
    }
    FetchedEmail {
        from: "Bulk Sender <big@fixture.invalid>".into(),
        to: "alpha@fixture.invalid".into(),
        cc: None,
        reply_to: None,
        bcc: None,
        subject: format!("Oversized body {mb} MiB"),
        date: date_of(900_000),
        body_text: body,
        html_body: None,
        has_attachments: false,
        server_has_attachments: None,
        message_id: Some("<big-body@fixture.invalid>".into()),
        attachments: Vec::new(),
        flags: MessageFlags::seen(true),
        calendar_ics: None,
        event: None,
    }
}

/// `EPOCH` plus `n` minutes, as an RFC 2822 `Date:` header.
///
/// Fixed offset rather than a local timezone: the header, and so the sort key
/// the dump prints, must not depend on where the fixture is built.
fn date_of(n: usize) -> String {
    let base = chrono::DateTime::parse_from_rfc3339(EPOCH).expect("EPOCH parses");
    let tz = FixedOffset::east_opt(3600).expect("+01:00");
    tz.from_utc_datetime(&(base.naive_utc() + chrono::Duration::minutes(n as i64)))
        .to_rfc2822()
}

fn title(word: &str) -> String {
    let mut c = word.chars();
    c.next()
        .map(|f| f.to_uppercase().collect::<String>() + c.as_str())
        .unwrap_or_default()
}

fn tree_size(root: &Path) -> u64 {
    walkdir::WalkDir::new(root)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter_map(|e| e.metadata().ok())
        .filter(|m| m.is_file())
        .map(|m| m.len())
        .sum()
}
