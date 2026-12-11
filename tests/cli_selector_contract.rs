//! The `mp://` selector contract, end to end through the binary (#0050).
//!
//! This file used to pin the opposite property: every path-taking command
//! declined, because `.md` messages were gone (#0038) and nothing could name a
//! message yet. The selector contract is what replaced that stop-gate, so the
//! tests are now positive, with one decline kept: a filesystem path where a
//! selector is expected is still refused, and refused with the reason rather
//! than searched.
//!
//! The binary is run rather than the library called, because the contract is
//! the CLI surface: exit codes, the selectors printed on stdout and the errors
//! printed on stderr. `HOME` and `MAILYPOPPINS_DATA_DIR` point into a temp
//! tree, so nothing here reads the real mailstore or the network.
//!
//! Since P4-U6 the draft commands start a daemon on demand, and that daemon
//! outlives the temp tree it was reading. Both fixtures therefore own a
//! [`support::parity::SandboxRoot`], which stops it when the test ends;
//! everything else about the suite is unchanged.

mod support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use mailypoppins::ingest::{ingest_message, IngestInput};
use mailypoppins::parse::FetchedEmail;
use mailypoppins::selector::{self, Namespace};
use mailypoppins::store::{BlobStore, Store};
use tempfile::TempDir;

use support::parity::SandboxRoot;

const MP: &str = env!("CARGO_BIN_EXE_mp");
const ACCOUNT: &str = "work";

/// A temp `HOME` plus data directory with one configured account, which is all
/// any command here needs: no password, no server, no network.
struct Fixture {
    tmp: SandboxRoot,
}

impl Fixture {
    fn new() -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let config_dir = tmp.path().join("config");
        fs::create_dir_all(&config_dir).expect("config dir");
        fs::write(
            config_dir.join("config.toml"),
            format!("[[accounts]]\nname = \"{ACCOUNT}\"\ndefault_from = \"me@example.com\"\n"),
        )
        .expect("write config");
        let data = tmp.path().join("data");
        Self {
            tmp: SandboxRoot::new(tmp, data),
        }
    }

    fn home(&self) -> PathBuf {
        self.tmp.path().join("home")
    }

    fn config(&self) -> PathBuf {
        self.tmp.path().join("config")
    }

    fn data(&self) -> PathBuf {
        self.tmp.path().join("data")
    }

    fn drafts_dir(&self) -> PathBuf {
        self.data().join("accounts").join(ACCOUNT).join("drafts")
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(MP)
            .args(args)
            .env("HOME", self.home())
            .env("MAILYPOPPINS_CONFIG_DIR", self.config())
            .env("MAILYPOPPINS_DATA_DIR", self.data())
            .output()
            .expect("mp must run")
    }

    /// stdout of a command that must succeed.
    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "mp {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// stderr of a command that must fail.
    fn err(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(!out.status.success(), "mp {args:?} unexpectedly succeeded");
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    /// Ingest one message into `mailbox` of the account's store, the way a
    /// sync does. Paths are built by hand rather than through `config`,
    /// because the test process must not mutate its own environment: the
    /// integration tests of one binary share it.
    fn ingest(&self, mailbox: &str, uid: i64, message_id: &str, subject: &str) {
        let account_dir = self.data().join("accounts").join(ACCOUNT);
        fs::create_dir_all(&account_dir).expect("account dir");
        let store = Store::open(account_dir.join("store.sqlite3")).expect("store");
        let blobs = BlobStore::new(account_dir.join("blobs"));
        let email = FetchedEmail {
            from: "Sender <sender@example.com>".to_string(),
            to: "me@example.com".to_string(),
            cc: None,
            reply_to: None,
            bcc: None,
            subject: subject.to_string(),
            date: "Mon, 01 Jan 2026 09:00:00 +0000".to_string(),
            body_text: format!("body of {subject}"),
            html_body: None,
            has_attachments: false,
            server_has_attachments: None,
            message_id: Some(format!("<{message_id}>")),
            attachments: Vec::new(),
            flags: Default::default(),
            calendar_ics: None,
            event: None,
        };
        ingest_message(
            &store,
            &blobs,
            &IngestInput {
                account: ACCOUNT,
                mailbox,
                uid,
                email: &email,
                raw: None,
            },
        )
        .expect("ingest");
    }
}

/// Write a draft the way an agent does: straight into `drafts/`, with no id
/// and without telling the application.
fn external_draft(dir: &Path, name: &str, subject: &str) -> PathBuf {
    fs::create_dir_all(dir).expect("drafts dir");
    let path = dir.join(name);
    fs::write(
        &path,
        format!("---\nto: a@example.com\nsubject: {subject}\nstatus: draft\n---\n\nWritten by an agent\n"),
    )
    .expect("write draft");
    path
}

/// Every `mp://` selector printed on stdout, in order.
fn selectors_in(text: &str) -> Vec<String> {
    text.split_whitespace()
        .filter(|word| word.starts_with(selector::SCHEME))
        .map(|word| word.trim_end_matches(&[',', '.'][..]).to_string())
        .collect()
}

// ---------------------------------------------------------------------------
// The decline that stays
// ---------------------------------------------------------------------------

/// No command accepts a filesystem path where a selector is expected, and the
/// refusal names the mistake instead of reporting "no match for ./x.md".
///
/// This is the one property carried over from the file-decline era, and it is
/// the reason `mp draft path` exists: there is exactly one direction between the two
/// namings, and it is selector to path.
#[test]
fn a_path_is_refused_where_a_selector_is_expected() {
    let fx = Fixture::new();
    let path = external_draft(&fx.drafts_dir(), "2026-07-01-note.md", "Note");
    let path = path.to_string_lossy().into_owned();

    for args in [
        vec!["draft", "send", path.as_str()],
        vec!["draft", "approve", path.as_str()],
        vec!["draft", "unapprove", path.as_str()],
        vec!["draft", "validate", path.as_str()],
        vec!["draft", "path", path.as_str()],
        vec!["draft", "edit", path.as_str()],
        vec!["mail", "archive", path.as_str()],
        vec!["mail", "move", path.as_str(), "inbox"],
        vec!["mail", "delete", path.as_str()],
        vec!["attachment", "open", path.as_str()],
        vec!["attachment", "save", path.as_str()],
        vec!["draft", "reply", path.as_str()],
        vec!["draft", "forward", path.as_str()],
        vec!["event", "respond", path.as_str(), "accept"],
        // A relative path, and one that does not exist at all.
        vec!["mail", "archive", "./inbox/message.md"],
        vec!["draft", "send", "drafts/gone.md"],
    ] {
        let stderr = fx.err(&args);
        assert!(
            stderr.contains("looks like a filesystem path"),
            "mp {args:?} must name the mistake: {stderr}"
        );
        assert!(
            !stderr.contains("No such file or directory"),
            "mp {args:?} must not surface a raw I/O error: {stderr}"
        );
    }
}

// ---------------------------------------------------------------------------
// Printed selectors round-trip
// ---------------------------------------------------------------------------

/// Every selector any command prints parses back, and `mp draft path` turns one into
/// a path that exists. Those are two of the ticket's acceptance criteria and
/// they are the whole reason the printed form is the fully qualified one.
#[test]
fn printed_selectors_round_trip_and_mp_path_lands_on_a_real_file() {
    let fx = Fixture::new();
    let printed = fx.ok(&["draft", "new", "quarterly-update"]);
    let created = selectors_in(&printed);
    assert_eq!(
        created.len(),
        1,
        "mp draft new prints one selector: {printed}"
    );
    let selector = &created[0];

    // It parses, and it parses into the account and mailbox it claims.
    let query = selector::parse_in(selector, Namespace::Drafts, ACCOUNT, None)
        .expect("a printed selector parses");
    assert_eq!(query.account, ACCOUNT);
    assert_eq!(query.mailbox.as_deref(), Some(selector::DRAFTS_MAILBOX));

    // `mp draft path` is the only edge back to the filesystem, and it lands on the
    // file `mp draft new` wrote.
    let path = PathBuf::from(fx.ok(&["draft", "path", selector]).trim());
    assert!(path.exists(), "{} must exist", path.display());
    assert_eq!(path.parent(), Some(fx.drafts_dir().as_path()));

    // The listing prints the same selector, and it parses too.
    let listed = selectors_in(&fx.ok(&["draft", "list"]));
    assert_eq!(listed, vec![selector.clone()]);
    for listed in &listed {
        selector::parse(listed).expect("a listed selector parses");
    }

    // The elided forms name the same draft as the canonical one.
    let key = query.key;
    assert_eq!(
        fx.ok(&["draft", "path", &key]).trim(),
        path.to_string_lossy()
    );
    assert_eq!(
        fx.ok(&["draft", "path", &format!("drafts/{key}")]).trim(),
        path.to_string_lossy()
    );
}

/// Renaming a draft file keeps its selector working, because identity is the
/// `id:` field and not the filename. This is the property that makes it safe
/// for an agent to reorganise `drafts/`.
#[test]
fn renaming_a_draft_keeps_its_selector_working() {
    let fx = Fixture::new();
    external_draft(&fx.drafts_dir(), "before.md", "Renamed later");
    let selector = selectors_in(&fx.ok(&["draft", "list"]))
        .pop()
        .expect("the agent's draft is listed");

    let before = PathBuf::from(fx.ok(&["draft", "path", &selector]).trim());
    let after = fx.drafts_dir().join("completely-different-name.md");
    fs::rename(&before, &after).expect("rename");

    assert_eq!(
        fx.ok(&["draft", "path", &selector]).trim(),
        after.to_string_lossy()
    );
    assert!(
        fx.ok(&["draft", "list"]).contains(&selector),
        "the renamed draft keeps its place in the listing"
    );
}

// ---------------------------------------------------------------------------
// #0144: a pipe gets the bare selector
// ---------------------------------------------------------------------------

/// What `$(...)` makes of a command's stdout: the trailing newlines go.
fn captured(stdout: &str) -> &str {
    stdout.trim_end_matches('\n')
}

/// `sel=$(mp draft new x) && mp draft path "$sel"`, the scenario #0144 was filed on: a
/// pipe receives the selector alone, with no check mark in front of it, and
/// the next command takes it as it is.
#[test]
fn a_piped_mp_new_prints_the_bare_selector_mp_path_accepts() {
    let fx = Fixture::new();
    let printed = fx.ok(&["draft", "new", "piped"]);
    let sel = captured(&printed);
    assert!(
        sel.starts_with(selector::SCHEME) && !sel.contains(char::is_whitespace),
        "a pipe gets one bare selector: {printed:?}"
    );
    let path = PathBuf::from(fx.ok(&["draft", "path", sel]).trim());
    assert!(path.is_file(), "{} must exist", path.display());

    // `mp draft approve` hands the same selector back, both when it approves
    // and when there is nothing left to approve.
    assert_eq!(captured(&fx.ok(&["draft", "approve", sel])), sel);
    assert_eq!(captured(&fx.ok(&["draft", "approve", sel])), sel);
}

/// `mp draft reply` and `mp draft forward` print the source and the new draft on a
/// terminal; a pipe receives only the new draft's selector.
#[test]
fn a_piped_mp_reply_prints_only_the_new_drafts_selector() {
    let fx = Fixture::new();
    fx.ingest("inbox", 1, "question@example.com", "A question");

    for verb in ["reply", "forward"] {
        let printed = fx.ok(&["draft", verb, "question@example.com"]);
        let sel = captured(&printed);
        assert!(
            sel.starts_with(&format!("{}{ACCOUNT}/drafts/", selector::SCHEME))
                && !sel.contains(char::is_whitespace),
            "mp draft {verb} piped prints the draft's selector alone: {printed:?}"
        );
        let path = PathBuf::from(fx.ok(&["draft", "path", sel]).trim());
        assert!(path.is_file(), "{} must exist", path.display());
    }
}

/// On a terminal the output is the decorated one it always was. `script`
/// gives the command a pseudo-terminal; the util-linux spelling is Linux's.
/// The terminal also shows stderr (the missing-secret warning), so only the
/// trailing stdout lines are compared.
#[cfg(target_os = "linux")]
#[test]
fn on_a_terminal_mp_new_and_mp_reply_keep_the_check_mark() {
    let fx = Fixture::new();
    fx.ingest("inbox", 1, "question@example.com", "A question");
    let in_a_terminal = |args: &str| -> String {
        let out = Command::new("script")
            .args(["-qec", &format!("'{MP}' {args}"), "/dev/null"])
            .env("HOME", fx.home())
            .env("MAILYPOPPINS_CONFIG_DIR", fx.config())
            .env("MAILYPOPPINS_DATA_DIR", fx.data())
            .env("NO_COLOR", "1")
            .output()
            .expect("script must run");
        assert!(out.status.success(), "mp {args} in a terminal failed");
        String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n")
    };

    let printed = in_a_terminal("draft new on-a-terminal");
    let created = selectors_in(&printed);
    assert_eq!(created.len(), 1, "{printed:?}");
    assert!(
        printed.ends_with(&format!("\n\u{2713} {}\n", created[0])),
        "{printed:?}"
    );

    let printed = in_a_terminal("draft reply question@example.com");
    let lines: Vec<&str> = printed.lines().rev().take(2).collect();
    assert_eq!(
        lines[1],
        format!(
            "\u{2713} reply to mp://{ACCOUNT}/inbox/{}",
            selector::encode("question@example.com")
        )
    );
    assert!(lines[0].starts_with(&format!("mp://{ACCOUNT}/drafts/")));
}

// ---------------------------------------------------------------------------
// TKT-0045: freshness
// ---------------------------------------------------------------------------

/// A draft created by another process appears in `mp draft list` within one second
/// and without a restart, which is the [TKT-0045] scenario and this ticket's
/// acceptance test for it.
///
/// Two halves, because the product has two readers. `mp draft list` is a fresh
/// process that refreshes the index at engine start, so its bound is its own
/// startup. The TUI is a long-running process, and what it polls is
/// [`mailypoppins::store::drafts::fingerprint`]; the loop below is that poll, run at
/// the same one-second budget the event loop gives it.
#[test]
fn an_externally_written_draft_shows_up_within_one_second() {
    let fx = Fixture::new();
    external_draft(&fx.drafts_dir(), "first.md", "First");
    assert_eq!(selectors_in(&fx.ok(&["draft", "list"])).len(), 1);

    let before = mailypoppins::store::drafts::fingerprint(&fx.drafts_dir());
    let started = Instant::now();
    external_draft(&fx.drafts_dir(), "second.md", "Second");

    // The long-running reader: the stat-only poll notices, inside its budget.
    let mut noticed = None;
    while started.elapsed() < Duration::from_secs(1) {
        let now = mailypoppins::store::drafts::fingerprint(&fx.drafts_dir());
        if now != before {
            noticed = Some(started.elapsed());
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let noticed = noticed.expect("the poll must see the new draft within one second");
    assert!(noticed < Duration::from_secs(1));

    // The fresh reader: it is listed, with its subject, and the first draft is
    // still there.
    let listing = fx.ok(&["draft", "list"]);
    assert_eq!(selectors_in(&listing).len(), 2, "{listing}");
    assert!(listing.contains("Second"), "{listing}");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the whole scenario must fit in the one-second budget"
    );
}

// ---------------------------------------------------------------------------
// Ambiguity
// ---------------------------------------------------------------------------

/// The same message in two mailboxes, the cross-mailbox copy, is never
/// resolved by a rule the user cannot see: the error lists both fully
/// qualified selectors and `--mailbox` picks one.
#[test]
fn an_ambiguous_key_lists_both_selectors_and_mailbox_resolves_it() {
    let fx = Fixture::new();
    let key = "shared@example.com";
    fx.ingest("inbox", 1, key, "Copied everywhere");
    fx.ingest("archive", 1, key, "Copied everywhere");

    let stderr = fx.err(&["attachment", "save", key]);
    assert!(
        stderr.contains("--mailbox"),
        "the ambiguity must name the flag that resolves it: {stderr}"
    );
    for mailbox in ["inbox", "archive"] {
        let candidate = format!("mp://{ACCOUNT}/{mailbox}/{}", selector::encode(key));
        assert!(
            stderr.contains(&candidate),
            "the ambiguity must list {candidate}: {stderr}"
        );
    }

    // Named, it resolves: the failure is now about the message itself (it has
    // no attachments to save), and it names the one selector it settled on.
    let stderr = fx.err(&["attachment", "save", "--mailbox", "inbox", key]);
    assert!(
        stderr.contains("has no attachments"),
        "--mailbox must resolve the ambiguity: {stderr}"
    );
    assert!(
        stderr.contains(&format!("mp://{ACCOUNT}/inbox/{}", selector::encode(key))),
        "the resolved selector is reported in full: {stderr}"
    );
    // The selector's own mailbox segment does the same job.
    let stderr = fx.err(&["attachment", "save", &format!("archive/{key}")]);
    assert!(stderr.contains("has no attachments"), "{stderr}");
    assert!(
        stderr.contains(&format!("mp://{ACCOUNT}/archive/{}", selector::encode(key))),
        "{stderr}"
    );
}

/// A key that matches nothing names the namespace it searched, so "no such
/// message" is distinguishable from "you asked the wrong index".
#[test]
fn an_unknown_key_names_the_namespace_it_searched() {
    let fx = Fixture::new();
    fx.ingest("inbox", 1, "known@example.com", "Known");

    let stderr = fx.err(&["attachment", "save", "unknown@example.com"]);
    assert!(stderr.contains("received mail"), "{stderr}");

    let stderr = fx.err(&["draft", "send", "0123456789abcdef"]);
    assert!(stderr.contains("drafts"), "{stderr}");
}

/// `mp <selector>` previews a draft, and a received-mail selector there is
/// still refused, with the command that reads one named: `mp mail search` prints
/// those selectors, and pasting one after a bare `mp` is the likely slip.
#[test]
fn a_received_selector_given_to_the_draft_preview_names_mp_show() {
    let fx = Fixture::new();
    fx.ingest("inbox", 1, "known@example.com", "Known");
    let selector = format!("mp://{ACCOUNT}/inbox/known@example.com");

    let stderr = fx.err(&[selector.as_str()]);
    assert!(
        stderr.contains(&format!("run `mp mail show {selector}`")),
        "{stderr}"
    );
}

/// PERSO-316, the mirror of the row above: `mp mail show` on a drafts selector is
/// refused, and the refusal names the way forward as well as the mistake.
/// `mp draft path <selector>` reads the draft and `mp draft list` lists the drafts; a
/// refusal that stops at "this command addresses received mail" left an agent
/// guessing which command reads a draft.
#[test]
fn a_drafts_selector_given_to_mp_show_names_mp_path_and_mp_list() {
    let fx = Fixture::new();
    // A store to address received mail in: without one `mp mail show` stops at
    // "no local store yet" before it reads the selector.
    fx.ingest("inbox", 1, "known@example.com", "Known");
    let printed = fx.ok(&["draft", "new", "shown-by-mistake"]);
    let selector = captured(&printed).to_string();
    assert!(
        selector.starts_with(&format!("{}{ACCOUNT}/drafts/", selector::SCHEME)),
        "mp draft new piped prints the draft's selector alone: {printed:?}"
    );

    let stderr = fx.err(&["mail", "show", &selector]);
    // The explanation it has always given stays.
    assert!(
        stderr.contains(&format!(
            "{selector} names the reserved mailbox `drafts`, which holds local drafts; \
             this command addresses received mail"
        )),
        "{stderr}"
    );
    // And it names the commands that do read drafts.
    assert!(
        stderr.contains("mp draft path"),
        "the refusal names `mp draft path <selector>`, which reads a draft: {stderr}"
    );
    assert!(
        stderr.contains("mp draft list"),
        "the refusal names `mp draft list`, which lists the drafts: {stderr}"
    );
}

/// PERSO-316, the same refusal on an account with no store yet: a drafts
/// selector is refused for what it is before the store is asked about, so the
/// answer is not "run `mp sync` first", which no sync would make true.
#[test]
fn a_drafts_selector_given_to_mp_show_before_any_sync_is_refused_as_a_draft() {
    let fx = Fixture::new();
    let selector = format!("{}{ACCOUNT}/drafts/ffb930b9eb194908", selector::SCHEME);

    let stderr = fx.err(&["mail", "show", &selector]);
    assert!(
        stderr.contains(&format!(
            "{selector} names the reserved mailbox `drafts`, which holds local drafts; \
             this command addresses received mail"
        )),
        "{stderr}"
    );
    assert!(stderr.contains("mp draft path"), "{stderr}");
    assert!(stderr.contains("mp draft list"), "{stderr}");
    assert!(
        !stderr.contains("mp sync"),
        "no sync gives a draft a received copy: {stderr}"
    );
}

// ---------------------------------------------------------------------------
// PERSO-155: a selector the store has no row for is fetched
// ---------------------------------------------------------------------------

/// `mp mail search` prints selectors for what the server holds, `mp://tum/sent/<id>`
/// for a sent message no sync stored among them, and `mp mail show` and `mp attachment save`
/// used to refuse those with "no match". A miss on a selector that names its
/// mailbox now asks the daemon's `message.fetch` for the message and reads it
/// again from the row the fetch settled on.
///
/// No test server exists, so the fetch that succeeds here is the one that
/// needs none: the store holds the message, but in the Inbox, and the fetch
/// answers with that row (`already_present`). The resolution, the fetch and
/// the second read are the same calls a real download makes.
#[test]
fn a_missing_sent_selector_is_fetched_and_then_shown_and_saved() {
    let fx = Fixture::new();
    let key = "sent-to-self@example.com";
    fx.ingest("inbox", 1, key, "Sent to myself");
    let sent = format!("mp://{ACCOUNT}/sent/{}", selector::encode(key));
    let inbox = format!("mp://{ACCOUNT}/inbox/{}", selector::encode(key));

    let out = fx.run(&["mail", "show", &sent]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "mp mail show {sent} failed: {stderr}");
    let shown = String::from_utf8_lossy(&out.stdout);
    assert!(shown.contains("Sent to myself"), "{shown}");
    assert!(
        shown.contains(&inbox),
        "the row the fetch settled on: {shown}"
    );
    assert!(
        stderr.contains("the store holds it in inbox"),
        "the notice names the mailbox the store holds the copy in: {stderr}"
    );
    assert!(
        !stderr.contains("from the server"),
        "no download happened, so none is announced: {stderr}"
    );

    // `mp attachment save` resolves through the same fallback, and fails only because
    // the message carries no attachment, naming the row it settled on.
    let stderr = fx.err(&["attachment", "save", &sent]);
    assert!(stderr.contains("has no attachments"), "{stderr}");
    assert!(stderr.contains(&inbox), "{stderr}");
}

/// #0141 review: a server-search hit from a folder the account ignores (a
/// `\Flagged` view, as Proton's Starred) is readable by `mp mail show`, as its
/// `.eml` export and its forward already were. The CLI used to refuse it
/// before asking the daemon, because the sidebar leaves the folder out.
#[test]
fn a_hit_from_an_ignored_folder_is_fetched_by_mp_show() {
    use mailypoppins::catalogue::listing::{self, ListedFolder};
    let fx = Fixture::new();
    let key = "starred@example.com";
    fx.ingest("inbox", 1, key, "Starred one");
    let store = Store::open(
        fx.data()
            .join("accounts")
            .join(ACCOUNT)
            .join("store.sqlite3"),
    )
    .expect("store");
    listing::replace(
        &store,
        ACCOUNT,
        &[
            ListedFolder::named("INBOX"),
            ListedFolder::named("Starred").with_attributes(&["\\Flagged"]),
        ],
    )
    .expect("listing");

    let starred = format!("mp://{ACCOUNT}/Starred/{}", selector::encode(key));
    let out = fx.run(&["mail", "show", &starred]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "mp mail show {starred} failed: {stderr}"
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("Starred one"),
        "{stderr}"
    );
}

/// A message the server cannot hand over either (here: no credentials, no
/// server) fails with both halves of the story, and a selector that names no
/// mailbox fetches nothing: the miss stays the plain "no match" it was. A
/// mailbox the server does not list is the daemon's refusal to make, in its
/// own words (#0141): the CLI no longer pre-checks the sidebar, which left a
/// hit from an ignored folder (Proton's All Mail) unreadable by `mp mail show`.
#[test]
fn a_failed_fetch_names_the_miss_and_a_bare_key_fetches_nothing() {
    let fx = Fixture::new();
    fx.ingest("inbox", 1, "known@example.com", "Known");
    let sent = format!("mp://{ACCOUNT}/sent/unknown@example.com");

    for [noun, verb] in [["mail", "show"], ["attachment", "save"]] {
        let stderr = fx.err(&[noun, verb, &sent]);
        assert!(
            stderr.contains(&format!(
                "no match for unknown@example.com in the received mail index of {ACCOUNT}/sent, \
                 and fetching it from the server failed"
            )),
            "mp {noun} {verb}: {stderr}"
        );

        // A bare key: nothing to tell the server, so the miss is reported as
        // it always was.
        let stderr = fx.err(&[noun, verb, "unknown@example.com"]);
        assert!(
            stderr.contains("received mail"),
            "mp {noun} {verb}: {stderr}"
        );
        assert!(
            !stderr.contains("fetch it"),
            "mp {noun} {verb}: no mailbox to fetch from: {stderr}"
        );

        // A mailbox the server never listed: the daemon refuses the fetch and
        // says why, after the miss.
        let stderr = fx.err(&[noun, verb, "nope/unknown@example.com"]);
        assert!(
            stderr.contains(&format!(
                "no match for unknown@example.com in the received mail index of {ACCOUNT}/nope, \
                 and the daemon will not fetch it: the server listed no folder 'nope'"
            )),
            "mp {noun} {verb}: {stderr}"
        );
    }
}

/// Every other command that takes a received selector resolves a selector
/// the store lacks the same way: `mp draft reply`, `mp draft forward` and
/// `mp event respond` fetch it and act on the row the fetch settled on, which here is the copy
/// the store holds in the Inbox (PERSO-155).
#[test]
fn reply_forward_and_invite_fetch_a_missing_selector_too() {
    let fx = Fixture::new();
    let key = "sent-to-self@example.com";
    fx.ingest("inbox", 1, key, "Sent to myself");
    let sent = format!("mp://{ACCOUNT}/sent/{}", selector::encode(key));
    // A piped reply prints the new draft's selector alone, so the row it
    // settled on is read off the notice and the draft's own frontmatter.
    for verb in ["reply", "forward"] {
        let out = fx.run(&["draft", verb, &sent]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "mp draft {verb} failed: {stderr}");
        assert!(
            stderr.contains("the store holds it in inbox"),
            "mp draft {verb}: {stderr}"
        );
        let draft = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let path = fx.ok(&["draft", "path", &draft]);
        let written = fs::read_to_string(path.trim()).expect("the draft file");
        assert!(
            written.contains("Sent to myself"),
            "mp draft {verb}: {written}"
        );
    }

    // The Inbox copy is no invitation, which is the refusal the RSVP reaches
    // once the selector resolves; before the fix it never got past "no match".
    let stderr = fx.err(&["event", "respond", &sent, "accept"]);
    assert!(!stderr.contains("no match"), "{stderr}");
    assert!(stderr.contains("the store holds it in inbox"), "{stderr}");
}

/// `mp mail archive`, `mp mail delete` and `mp mail move` fetch a missing selector too, but
/// do not act on a copy the store holds in another mailbox: the Inbox and Sent
/// copies of a message sent to oneself are two messages on the server, so the
/// refusal names the stored copy's selector and leaves it where it is
/// (PERSO-155, PERSO-235).
#[test]
fn archive_delete_and_move_fetch_a_missing_selector_but_leave_another_mailboxs_copy() {
    let fx = Fixture::new();
    let key = "sent-to-self@example.com";
    fx.ingest("inbox", 1, key, "Sent to myself");
    let sent = format!("mp://{ACCOUNT}/sent/{}", selector::encode(key));
    let inbox = format!("mp://{ACCOUNT}/inbox/{}", selector::encode(key));

    let sent_cases: [&[&str]; 3] = [
        &["mail", "archive", &sent],
        &["mail", "delete", &sent],
        &["mail", "move", &sent, "archive"],
    ];
    for args in sent_cases {
        let command = args[1];
        let stderr = fx.err(args);
        assert!(
            stderr.contains(&format!("the store holds that message in inbox as {inbox}")),
            "mp {command}: {stderr}"
        );
        assert!(
            stderr.contains(&format!("{command} that selector")),
            "mp {command}: {stderr}"
        );
    }
    let shown = fx.ok(&["mail", "show", &inbox]);
    assert!(
        shown.contains("Sent to myself"),
        "the Inbox copy stayed: {shown}"
    );

    // A message the server cannot hand over either fails with both halves.
    let unknown = format!("mp://{ACCOUNT}/sent/unknown@example.com");
    let unknown_cases: [&[&str]; 5] = [
        &["mail", "archive", &unknown],
        &["mail", "delete", &unknown],
        &["mail", "move", &unknown, "archive"],
        &["draft", "reply", &unknown],
        &["draft", "forward", &unknown],
    ];
    for args in unknown_cases {
        let command = args[1];
        let stderr = fx.err(args);
        assert!(
            stderr.contains("and fetching it from the server failed"),
            "mp {command}: {stderr}"
        );
    }
}

// ---------------------------------------------------------------------------
// Cross-account selectors (#0073 follow-up)
// ---------------------------------------------------------------------------

/// A two-account config whose first account is the default. Every command here
/// runs *without* `-A`, so a selector that names the second account is the only
/// thing telling the binary which account to touch: the property under test is
/// that the account is resolved from the selector before any store is opened.
struct XAcctFixture {
    tmp: SandboxRoot,
}

impl XAcctFixture {
    const DEFAULT: &'static str = "perso";
    const OTHER: &'static str = "tum";

    fn new() -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let config_dir = tmp.path().join("config");
        fs::create_dir_all(&config_dir).expect("config dir");
        fs::write(
            config_dir.join("config.toml"),
            format!(
                "[[accounts]]\nname = \"{d}\"\ndefault_from = \"me@{d}.example\"\n\n\
                 [[accounts]]\nname = \"{o}\"\ndefault_from = \"me@{o}.example\"\n",
                d = Self::DEFAULT,
                o = Self::OTHER,
            ),
        )
        .expect("write config");
        let data = tmp.path().join("data");
        Self {
            tmp: SandboxRoot::new(tmp, data),
        }
    }

    fn data(&self) -> PathBuf {
        self.tmp.path().join("data")
    }

    fn drafts_dir(&self, account: &str) -> PathBuf {
        self.data().join("accounts").join(account).join("drafts")
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(MP)
            .args(args)
            .env("HOME", self.tmp.path().join("home"))
            .env("MAILYPOPPINS_CONFIG_DIR", self.tmp.path().join("config"))
            .env("MAILYPOPPINS_DATA_DIR", self.data())
            .output()
            .expect("mp must run")
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "mp {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn err(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(!out.status.success(), "mp {args:?} unexpectedly succeeded");
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    /// Write a draft with a fixed `id:` into an account, the way an agent does.
    fn draft(&self, account: &str, id: &str, subject: &str) {
        let dir = self.drafts_dir(account);
        fs::create_dir_all(&dir).expect("drafts dir");
        fs::write(
            dir.join(format!("{id}.md")),
            format!(
                "---\nid: {id}\nto: a@example.com\nsubject: {subject}\nstatus: draft\n---\n\nBody\n"
            ),
        )
        .expect("write draft");
    }

    /// Ingest one received message into an account's store, the way sync does.
    fn ingest(&self, account: &str, mailbox: &str, message_id: &str, subject: &str) {
        let account_dir = self.data().join("accounts").join(account);
        fs::create_dir_all(&account_dir).expect("account dir");
        let store = Store::open(account_dir.join("store.sqlite3")).expect("store");
        let blobs = BlobStore::new(account_dir.join("blobs"));
        let email = FetchedEmail {
            from: "Sender <sender@example.com>".to_string(),
            to: "me@example.com".to_string(),
            cc: None,
            reply_to: None,
            bcc: None,
            subject: subject.to_string(),
            date: "Mon, 01 Jan 2026 09:00:00 +0000".to_string(),
            body_text: format!("body of {subject}"),
            html_body: None,
            has_attachments: false,
            server_has_attachments: None,
            message_id: Some(format!("<{message_id}>")),
            attachments: Vec::new(),
            flags: Default::default(),
            calendar_ics: None,
            event: None,
        };
        ingest_message(
            &store,
            &blobs,
            &IngestInput {
                account,
                mailbox,
                uid: 1,
                email: &email,
                raw: None,
            },
        )
        .expect("ingest");
    }
}

/// The reported bug: `mp draft delete mp://tum/drafts/<id>` under a `perso` default
/// deleted nothing and reported a wrong-store miss. It must resolve the account
/// from the selector, delete the draft in `tum`, and leave `perso` untouched.
#[test]
fn a_cross_account_drafts_selector_deletes_from_its_own_account() {
    let fx = XAcctFixture::new();
    fx.draft(
        XAcctFixture::OTHER,
        "4cd422197faf4a57",
        "Cross-account draft",
    );
    // A same-id draft in the default account would be the wrong one to touch.
    fx.draft(
        XAcctFixture::DEFAULT,
        "4cd422197faf4a57",
        "Default-account draft",
    );

    // No `-A`: the selector's account is the only thing naming `tum`.
    let out = fx.ok(&["draft", "delete", "mp://tum/drafts/4cd422197faf4a57"]);
    assert!(out.contains("mp://tum/drafts/4cd422197faf4a57"), "{out}");

    // The `tum` draft is gone; the identically-keyed `perso` draft is not.
    let tum_list = fx.ok(&["draft", "list", "-A", "tum"]);
    assert!(
        !tum_list.contains("4cd422197faf4a57"),
        "tum draft survived: {tum_list}"
    );
    let perso_list = fx.ok(&["draft", "list"]);
    assert!(
        perso_list.contains("4cd422197faf4a57"),
        "perso draft was touched: {perso_list}"
    );
}

/// A received-namespace read command honours a cross-account selector too: it
/// resolves the message in `tum`'s store, not the default's. The read fails
/// only because the message has no attachments, and it names the `tum`
/// selector it settled on, proving it searched the right store.
#[test]
fn a_cross_account_received_selector_reads_from_its_own_account() {
    let fx = XAcctFixture::new();
    fx.ingest(
        XAcctFixture::OTHER,
        "inbox",
        "xacct@example.com",
        "In tum inbox",
    );

    // Without the fix this reported "no local store yet" or a wrong-store miss
    // against `perso`; now it finds the `tum` message and reports no
    // attachments to save.
    let stderr = fx.err(&["attachment", "save", "mp://tum/inbox/xacct@example.com"]);
    assert!(stderr.contains("has no attachments"), "{stderr}");
    assert!(
        stderr.contains("mp://tum/inbox/xacct@example.com"),
        "{stderr}"
    );
}

/// A command bound to its account's transport before the selector is parsed
/// (`mp draft send`) refuses a cross-account selector loudly, naming both accounts,
/// rather than sending from the wrong one.
#[test]
fn a_send_bound_to_another_account_fails_loudly_on_a_cross_account_selector() {
    let fx = XAcctFixture::new();
    fx.draft(XAcctFixture::OTHER, "sendme00000000ff", "Would-be send");

    let stderr = fx.err(&["draft", "send", "mp://tum/drafts/sendme00000000ff"]);
    assert!(stderr.contains("bound to 'perso'"), "{stderr}");
    assert!(stderr.contains("tum"), "{stderr}");
    // The failure is the guard, not a wrong-store miss or a transport error.
    assert!(!stderr.contains("no match"), "{stderr}");
}

/// A selector naming an account that is not configured fails where the account
/// is resolved, with the account named, instead of surfacing downstream as a
/// phantom miss against the default account's store.
#[test]
fn a_selector_naming_an_unconfigured_account_fails_with_that_account_named() {
    let fx = XAcctFixture::new();
    let stderr = fx.err(&["draft", "delete", "mp://ghost/drafts/whatever"]);
    assert!(stderr.contains("ghost"), "{stderr}");
    assert!(stderr.contains("not configured"), "{stderr}");
}

/// `mp mail delete` takes several selectors, each resolved in its own account: a
/// refusal is reported against its selector, the others are still deleted, and
/// the run ends in an error naming how many failed.
#[test]
fn delete_takes_several_selectors_and_reports_each_refusal() {
    let fx = XAcctFixture::new();
    fx.draft(XAcctFixture::DEFAULT, "aaaa000000000001", "First draft");
    fx.draft(XAcctFixture::OTHER, "bbbb000000000002", "Second draft");

    let stderr = fx.err(&[
        "draft",
        "delete",
        "mp://perso/drafts/aaaa000000000001",
        "mp://ghost/drafts/whatever",
        "mp://tum/drafts/bbbb000000000002",
    ]);
    assert!(stderr.contains("mp://ghost/drafts/whatever: "), "{stderr}");
    assert!(stderr.contains("not configured"), "{stderr}");
    assert!(stderr.contains("1 of 3 deletes failed"), "{stderr}");

    let perso_list = fx.ok(&["draft", "list"]);
    assert!(!perso_list.contains("aaaa000000000001"), "{perso_list}");
    let tum_list = fx.ok(&["draft", "list", "-A", "tum"]);
    assert!(!tum_list.contains("bbbb000000000002"), "{tum_list}");
}

/// `mp event respond` on an invitation mail answers from the invitation's own account, as every other
/// received selector does, rather than from the default account's store.
#[test]
fn a_cross_account_invitation_selector_reads_from_its_own_account() {
    let fx = XAcctFixture::new();
    fx.ingest(
        XAcctFixture::OTHER,
        "inbox",
        "xacct@example.com",
        "In tum inbox",
    );

    let stderr = fx.err(&[
        "event",
        "respond",
        "mp://tum/inbox/xacct@example.com",
        "accept",
    ]);
    assert!(
        stderr.contains("mp://tum/inbox/xacct@example.com carries no invitation"),
        "{stderr}"
    );
}
