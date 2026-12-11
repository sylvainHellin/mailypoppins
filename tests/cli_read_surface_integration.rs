//! Contract for `mp mail show`, `mp mail list` and `mp draft list --json`, the CLI
//! read surface (#0062), and for the `--json` of `mp mail list`,
//! `mp mail search --local` and `mp contacts search`.
//!
//! The rendering is unit-tested in `src/read_cmd.rs`; what this pins is the
//! wiring the unit tests cannot see -- that the commands resolve a selector
//! through the same grammar every other received command takes, open the store
//! of the account the *selector* names rather than the default one (the #0073
//! follow-up rule), read the store and nothing else, and degrade instead of
//! erroring when the store cannot answer.
//!
//! `HOME`, `MAILYPOPPINS_CONFIG_DIR` and `MAILYPOPPINS_DATA_DIR` point at a
//! temporary tree, so nothing here reads the real mailstore or config.
//!
//! Since P4-U2 both commands start a daemon on demand, and that daemon outlives
//! the temp tree it was reading. The fixture is therefore a
//! [`support::parity::SandboxRoot`], which stops it when the test ends;
//! everything else about the suite is unchanged.

mod support;

use std::fs;
use std::path::Path;
use std::process::Command;

use mailypoppins::ingest::{ingest_message, IngestInput};
use mailypoppins::parse::{AttachmentData, FetchedEmail};
use mailypoppins::store::{BlobStore, Store};
use tempfile::TempDir;

use support::parity::SandboxRoot;

const MP: &str = env!("CARGO_BIN_EXE_mp");

fn email(from: &str, subject: &str, date: &str, body: &str) -> FetchedEmail {
    FetchedEmail {
        from: from.to_string(),
        to: "sylvain@example.com".to_string(),
        cc: None,
        reply_to: None,
        bcc: None,
        subject: subject.to_string(),
        date: date.to_string(),
        body_text: body.to_string(),
        html_body: None,
        has_attachments: false,
        server_has_attachments: None,
        message_id: Some(format!("<{subject}@example.com>")),
        attachments: Vec::new(),
        flags: Default::default(),
        calendar_ics: None,
        event: None,
    }
}

fn ingest(data: &Path, account: &str, mailbox: &str, uid: i64, message: &FetchedEmail) {
    let account_dir = data.join("accounts").join(account);
    fs::create_dir_all(&account_dir).expect("account dir");
    let store = Store::open(account_dir.join("store.sqlite3")).expect("store");
    let blobs = BlobStore::new(account_dir.join("blobs"));
    ingest_message(
        &store,
        &blobs,
        &IngestInput {
            account,
            mailbox,
            uid,
            email: message,
            raw: None,
        },
    )
    .expect("ingest");
}

/// Two accounts, so the account-from-selector rule has something to get wrong.
fn fixture_tree() -> SandboxRoot {
    let tmp = TempDir::new().expect("tempdir");
    let data = tmp.path().join("data");

    let config = r#"
[[accounts]]
name = "alpha"
default_from = "alpha@example.com"

[accounts.mailboxes.inbox]
server = "INBOX"

[[accounts]]
name = "beta"
default_from = "beta@example.com"
"#;
    let config_path = tmp.path().join("config/config.toml");
    fs::create_dir_all(config_path.parent().unwrap()).expect("config dir");
    fs::write(&config_path, config).expect("config");

    let mut reported = email(
        "Ivana <ivana@example.com>",
        "Bericht",
        "Thu, 2 Jul 2026 13:57:30 +0200",
        "the body of the report\n",
    );
    reported.cc = Some("petzold@example.com".to_string());
    reported.flags = mailypoppins::types::MessageFlags::seen(true);
    reported.has_attachments = true;
    reported.attachments = vec![AttachmentData {
        filename: "notes.pdf".to_string(),
        content: b"%PDF-1.4 notes".to_vec(),
        content_id: None,
    }];
    ingest(&data, "alpha", "inbox", 1, &reported);

    ingest(
        &data,
        "alpha",
        "inbox",
        2,
        &email(
            "bot@example.com",
            "Kickoff",
            "Wed, 1 Jul 2026 09:00:00 +0200",
            "kickoff\n",
        ),
    );
    ingest(
        &data,
        "alpha",
        "sent",
        1,
        &email(
            "alpha@example.com",
            "Re-Bericht",
            "Mon, 29 Jun 2026 12:00:00 +0000",
            "sent\n",
        ),
    );

    // The other account's message: only a selector that names `beta` may reach
    // it, and it must not appear in any of alpha's listings.
    ingest(
        &data,
        "beta",
        "inbox",
        1,
        &email(
            "someone@example.com",
            "Only-In-Beta",
            "Fri, 1 May 2026 05:00:00 +0000",
            "beta body\n",
        ),
    );

    SandboxRoot::new(tmp, data)
}

/// Run `mp` against the fixture tree; returns `(status ok, stdout, stderr)`.
fn run(tmp: &SandboxRoot, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(MP)
        .args(args)
        .env("HOME", tmp.path())
        .env("MAILYPOPPINS_CONFIG_DIR", tmp.path().join("config"))
        .env("MAILYPOPPINS_DATA_DIR", tmp.path().join("data"))
        .env("NO_COLOR", "1")
        .output()
        .expect("mp must run");
    (
        out.status.success(),
        String::from_utf8(out.stdout).expect("stdout is UTF-8"),
        String::from_utf8(out.stderr).expect("stderr is UTF-8"),
    )
}

/// `mp mail show` prints the stored body, the headers around it and the canonical
/// selector, from a bare Message-ID key.
#[test]
fn show_prints_one_message_from_a_bare_key() {
    let tmp = fixture_tree();
    let (ok, stdout, stderr) = run(&tmp, &["mail", "show", "Bericht@example.com"]);
    assert!(ok, "mp mail show failed: {stderr}");

    assert!(
        stdout.contains("From: Ivana <ivana@example.com>"),
        "{stdout}"
    );
    assert!(stdout.contains("Cc: petzold@example.com"), "{stdout}");
    assert!(stdout.contains("Subject: Bericht"), "{stdout}");
    assert!(
        stdout.contains("Selector: mp://alpha/inbox/Bericht@example.com"),
        "{stdout}"
    );
    assert!(stdout.contains("Flags: read"), "{stdout}");
    assert!(stdout.contains("notes.pdf (14 B)"), "{stdout}");
    assert!(
        stdout.trim_end().ends_with("the body of the report"),
        "{stdout}"
    );
}

/// `--json` is the parseable half, and the one output nothing can misread: the
/// body is a JSON string, so a body of `---` cannot be mistaken for a fence.
#[test]
fn show_json_carries_the_envelope_and_the_body() {
    let tmp = fixture_tree();
    let (ok, stdout, stderr) = run(
        &tmp,
        &["mail", "show", "--json", "inbox/Bericht@example.com"],
    );
    assert!(ok, "mp mail show --json failed: {stderr}");

    let value: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(value["selector"], "mp://alpha/inbox/Bericht@example.com");
    assert_eq!(value["account"], "alpha");
    assert_eq!(value["mailbox"], "inbox");
    assert_eq!(value["subject"], "Bericht");
    assert_eq!(value["flags"][0], "read");
    assert_eq!(value["attachments"][0]["name"], "notes.pdf");
    assert_eq!(value["body"], "the body of the report\n");
}

/// The #0073 follow-up rule: the account named in the selector wins over the
/// default, so a cross-account selector opens the right store instead of
/// reporting a phantom miss against the first configured account.
#[test]
fn a_selector_naming_another_account_reads_that_accounts_store() {
    let tmp = fixture_tree();
    let (ok, stdout, stderr) = run(
        &tmp,
        &["mail", "show", "mp://beta/inbox/Only-In-Beta@example.com"],
    );
    assert!(ok, "mp mail show across accounts failed: {stderr}");
    assert!(
        stdout.contains("Selector: mp://beta/inbox/Only-In-Beta@example.com"),
        "{stdout}"
    );
    assert!(stdout.trim_end().ends_with("beta body"), "{stdout}");
}

/// A selector that resolves to nothing is a named miss, not a backtrace.
#[test]
fn a_missing_message_is_a_clear_error() {
    let tmp = fixture_tree();
    let (ok, _, stderr) = run(&tmp, &["mail", "show", "nothing-here@example.com"]);
    assert!(!ok, "a miss must exit non-zero");
    assert!(stderr.contains("nothing-here@example.com"), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
}

/// `mp mail list -A alpha --mailbox inbox` lists that mailbox and nothing
/// else, in the store's own order, which is the order the TUI list shows.
#[test]
fn list_messages_lists_one_mailbox_of_one_account() {
    let tmp = fixture_tree();
    let (ok, stdout, stderr) = run(&tmp, &["mail", "list", "-A", "alpha", "--mailbox", "inbox"]);
    assert!(ok, "mp mail list failed: {stderr}");

    assert!(stdout.contains("Inbox (2 of 2):"), "{stdout}");
    assert!(
        stdout.contains("mp://alpha/inbox/Bericht@example.com"),
        "{stdout}"
    );
    assert!(
        stdout.contains("mp://alpha/inbox/Kickoff@example.com"),
        "{stdout}"
    );
    assert!(
        !stdout.contains("Re-Bericht"),
        "the sent mailbox is not listed: {stdout}"
    );
    assert!(
        !stdout.contains("Only-In-Beta"),
        "another account is never listed: {stdout}"
    );
    assert!(stdout.contains("Shown: 2 | In the store: 2"), "{stdout}");

    // The order is the store's, which `read::list_mailbox` and the TUI share.
    let store = Store::open(tmp.path().join("data/accounts/alpha/store.sqlite3")).expect("store");
    let rows = mailypoppins::store::read::list_mailbox(&store, "alpha", "inbox").expect("rows");
    let printed: Vec<&str> = stdout
        .lines()
        .filter_map(|line| line.split("mp://alpha/inbox/").nth(1))
        .filter_map(|rest| rest.split(' ').next())
        .collect();
    let expected: Vec<String> = rows
        .iter()
        .map(|row| row.message_id.trim_matches(['<', '>']).to_string())
        .collect();
    assert_eq!(printed, expected, "the listing follows the store's order");
}

/// Without `--mailbox` every mailbox of the account is listed, grouped, and the
/// limit applies per mailbox so a busy inbox cannot hide the others.
#[test]
fn list_messages_groups_every_mailbox_and_limits_per_group() {
    let tmp = fixture_tree();
    let (ok, stdout, stderr) = run(&tmp, &["mail", "list", "-n", "1"]);
    assert!(ok, "mp mail list failed: {stderr}");

    assert!(stdout.contains("Inbox (1 of 2):"), "{stdout}");
    assert!(
        stdout.contains("Sent (1 of 1):"),
        "the limit is per mailbox: {stdout}"
    );
    assert!(stdout.contains("Shown: 2 | In the store: 3"), "{stdout}");
}

/// An unknown mailbox names what it could have been rather than printing an
/// empty listing that reads like an empty mailbox.
#[test]
fn an_unknown_mailbox_is_an_error_that_names_the_known_ones() {
    let tmp = fixture_tree();
    let (ok, _, stderr) = run(&tmp, &["mail", "list", "--mailbox", "nope"]);
    assert!(!ok);
    assert!(stderr.contains("not a mailbox of alpha"), "{stderr}");
    assert!(stderr.contains("inbox"), "{stderr}");
}

/// A mailbox the store holds no rows for is an empty listing, not an error:
/// the account has a store, this mailbox has simply never received anything.
#[test]
fn an_empty_mailbox_is_not_an_error() {
    let tmp = fixture_tree();
    let (ok, _, stderr) = run(&tmp, &["mail", "list", "-A", "beta", "--mailbox", "sent"]);
    assert!(ok, "an empty mailbox is not an error: {stderr}");
}

/// `mp draft list --json` prints the draft listing as JSON and nothing else on
/// stdout: a file the refresh skips is still reported, on stderr, so a script
/// can pipe stdout straight into a JSON parser.
#[test]
fn list_json_prints_the_draft_listing_as_json_on_a_clean_stdout() {
    let tmp = fixture_tree();
    let drafts = tmp.path().join("data/accounts/alpha/drafts");
    fs::create_dir_all(&drafts).expect("drafts dir");
    fs::write(
        drafts.join("one.md"),
        "---\nto: a@example.com\nsubject: Hello\nstatus: draft\n---\n\nbody\n",
    )
    .expect("write draft");
    fs::write(drafts.join("broken.md"), "---\nto: [unclosed\n---\n").expect("write broken draft");

    let (ok, stdout, stderr) = run(&tmp, &["draft", "list", "--json"]);
    assert!(ok, "mp draft list --json failed: {stderr}");
    let listing: serde_json::Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {stdout}"));
    assert_eq!(listing["account"], "alpha");
    let rows = listing["drafts"].as_array().expect("a drafts array");
    assert_eq!(rows.len(), 1, "{stdout}");
    assert_eq!(rows[0]["status"], "draft");
    assert!(rows[0]["selector"]
        .as_str()
        .unwrap()
        .starts_with("mp://alpha/drafts/"));
    assert!(
        stderr.contains("broken.md"),
        "the skip warning stays on stderr: {stderr}"
    );
}

/// `mp mail list --json` is one object on a clean stdout: the mailboxes it
/// covered with their counts, and every listed message with the selector the
/// next command takes and the date as a UTC ISO 8601 instant.
#[test]
fn list_messages_json_is_one_object_with_selectors_and_iso_dates() {
    let tmp = fixture_tree();
    let (ok, stdout, stderr) = run(&tmp, &["mail", "list", "--json", "-n", "1"]);
    assert!(ok, "mp mail list --json failed: {stderr}");
    let listing: serde_json::Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {stdout}"));

    assert_eq!(listing["account"], "alpha");
    let inbox = listing["mailboxes"]
        .as_array()
        .expect("a mailboxes array")
        .iter()
        .find(|m| m["mailbox"] == "inbox")
        .expect("the inbox is listed");
    assert_eq!(inbox["label"], "Inbox");
    assert_eq!(inbox["total"], 2);
    assert_eq!(inbox["shown"], 1, "the limit is per mailbox");

    let messages = listing["messages"].as_array().expect("a messages array");
    assert_eq!(messages.len(), 2, "one inbox and one sent row: {stdout}");
    let first = &messages[0];
    assert_eq!(first["selector"], "mp://alpha/inbox/Bericht@example.com");
    assert_eq!(first["mailbox"], "inbox");
    assert_eq!(first["from"], "Ivana <ivana@example.com>");
    assert_eq!(first["to"], "sylvain@example.com");
    assert_eq!(first["cc"], "petzold@example.com");
    assert_eq!(first["subject"], "Bericht");
    assert_eq!(first["date"], "2026-07-02T11:57:30Z");
    assert_eq!(first["flags"][0], "read");
    assert_eq!(first["has_attachments"], true);
    assert!(
        !stdout.contains("Only-In-Beta"),
        "another account is never listed: {stdout}"
    );
}

/// `mp mail search --local --json` prints the ranked hits as one object, each
/// addressable by its selector, with the body only under `--full`.
#[test]
fn search_local_json_prints_the_hits_as_one_object() {
    let tmp = fixture_tree();
    let (ok, stdout, stderr) = run(&tmp, &["mail", "search", "--local", "--json", "Bericht"]);
    assert!(ok, "mp mail search --local --json failed: {stderr}");
    let results: serde_json::Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {stdout}"));
    assert_eq!(results["account"], "alpha");
    assert_eq!(results["query"], "Bericht");
    assert_eq!(results["source"], "local");
    // The store answered everything, so un-synced mail is not covered.
    assert_eq!(results["coverage"], "local");
    assert_eq!(results["local_terms"], serde_json::json!([]));
    let messages = results["messages"].as_array().expect("a messages array");
    assert!(
        messages
            .iter()
            .any(|m| m["selector"] == "mp://alpha/inbox/Bericht@example.com"),
        "{stdout}"
    );
    assert!(messages.iter().all(|m| m.get("body").is_none()), "{stdout}");

    let (ok, stdout, stderr) = run(
        &tmp,
        &[
            "mail",
            "search",
            "--local",
            "--json",
            "--full",
            "subject:Kickoff",
        ],
    );
    assert!(ok, "mp mail search --local --json --full failed: {stderr}");
    let results: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(results["messages"][0]["subject"], "Kickoff", "{stdout}");
    assert_eq!(results["messages"][0]["body"], "kickoff\n", "{stdout}");
}

/// `mp mail search --local --json` says when `--limit` cut the answer, and only
/// then (PERSO-175): alpha holds three messages after the date.
#[test]
fn search_local_json_says_when_the_limit_cut_the_answer() {
    let tmp = fixture_tree();
    for (limit, shown, truncated) in [("2", 2, true), ("3", 3, false), ("20", 3, false)] {
        let (ok, stdout, stderr) = run(
            &tmp,
            &[
                "mail",
                "search",
                "--local",
                "--json",
                "-n",
                limit,
                "after:2026-06-01",
            ],
        );
        assert!(
            ok,
            "mp mail search --local --json -n {limit} failed: {stderr}"
        );
        let results: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
        assert_eq!(
            results["messages"].as_array().map(Vec::len),
            Some(shown),
            "-n {limit}: {stdout}"
        );
        assert_eq!(results["truncated"], truncated, "-n {limit}: {stdout}");
    }
}

/// `mp mail search --local` answers `filename:` and `--filename` from the stored
/// attachment names (PERSO-130), case-insensitively, instead of refusing them.
#[test]
fn search_local_json_matches_an_attachment_filename() {
    let tmp = fixture_tree();
    for args in [
        &["mail", "search", "--local", "--json", "filename:NOTES.pdf"][..],
        &["mail", "search", "--local", "--json", "--filename", "notes"][..],
    ] {
        let (ok, stdout, stderr) = run(&tmp, args);
        assert!(ok, "{args:?} failed: {stderr}");
        let results: serde_json::Value = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {stdout}"));
        assert_eq!(results["source"], "local", "{stdout}");
        let selectors: Vec<&str> = results["messages"]
            .as_array()
            .expect("a messages array")
            .iter()
            .filter_map(|m| m["selector"].as_str())
            .collect();
        assert_eq!(
            selectors,
            vec!["mp://alpha/inbox/Bericht@example.com"],
            "{args:?}: {stdout}"
        );
    }

    let (ok, stdout, stderr) = run(
        &tmp,
        &["mail", "search", "--local", "--json", "filename:agenda"],
    );
    assert!(ok, "a filename with no match is not an error: {stderr}");
    let results: serde_json::Value = serde_json::from_str(&stdout).expect("valid JSON");
    assert_eq!(results["messages"], serde_json::json!([]), "{stdout}");
}

/// `mp contacts search --json` is one object whose rows carry the address, the
/// name and the counts the tier glyph is drawn from.
#[test]
fn contacts_search_json_prints_the_ranked_rows() {
    let tmp = fixture_tree();
    let (ok, stdout, stderr) = run(&tmp, &["contacts", "search", "--json", "ivana"]);
    assert!(ok, "mp contacts search --json failed: {stderr}");
    let results: serde_json::Value = serde_json::from_str(&stdout)
        .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {stdout}"));
    assert_eq!(results["account"], "alpha");
    assert_eq!(results["query"], "ivana");
    let contacts = results["contacts"].as_array().expect("a contacts array");
    let ivana = contacts
        .iter()
        .find(|c| c["address"] == "ivana@example.com")
        .unwrap_or_else(|| panic!("ivana is found: {stdout}"));
    assert_eq!(ivana["display_name"], "Ivana");
    for key in ["sent_to", "sent_cc", "received"] {
        assert!(ivana[key].is_u64(), "{key} is a count: {stdout}");
    }

    let (ok, _, stderr) = run(&tmp, &["contacts", "search", "--json", "--parsable"]);
    assert!(!ok, "--json and --parsable are two answers to one question");
    assert!(stderr.contains("cannot be used with"), "{stderr}");
}
