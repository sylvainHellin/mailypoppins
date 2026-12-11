//! The daemon gaps the desktop's M3 and M4 worked around client-side (#0131).
//!
//! Each section is one gap from #0131's list of M3 daemon gaps (PERSO-207),
//! in the list's order, and pins the daemon half of it over a live daemon and the
//! draft fixture: what a client may now rely on instead of reading or writing
//! a file behind the daemon's back.

mod support;

use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};
use tempfile::TempDir;

use mp_client::{ClientError, ClientInfo, ClientKind, Connection, Identity};
use mp_protocol::draft::{DraftCreated, DraftListing};
use mp_protocol::RpcError;

use mailypoppins::draft::{parse_email_draft, SIG_START};

use support::draft_fixture as fixture;
use support::parity::{socket_path, DaemonFixture};

/// Upper bound on any single wait: a connection, a handshake, one call.
const DEADLINE: Duration = Duration::from_secs(20);

/// The signature the rows below ask for by name.
const SIGNATURE: &str = "kurz";

/// Its one distinctive line, which a draft carrying it shows in its body.
const SIGNATURE_LINE: &str = "Gruss aus dem Daemon";

// ---------------------------------------------------------------------------
// The fixture
// ---------------------------------------------------------------------------

/// A seeded root with one signature file, and a daemon serving it. The field
/// order is the drop order.
struct Slice {
    #[allow(dead_code)]
    daemon: DaemonFixture,
    tmp: TempDir,
}

impl Slice {
    fn start() -> Slice {
        let tmp = TempDir::new().expect("a temporary root");
        fixture::seed(tmp.path());
        let signatures = tmp.path().join("signatures");
        std::fs::create_dir_all(&signatures).expect("the signatures directory");
        std::fs::write(
            signatures.join(format!("{SIGNATURE}.md")),
            format!("{SIGNATURE_LINE}\n"),
        )
        .expect("a signature file");
        let daemon = DaemonFixture::start(tmp.path());
        Slice { daemon, tmp }
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    async fn connect(&self) -> Connection {
        let mut conn = within(
            "Connection::connect",
            Connection::connect(&socket_path(self.root())),
        )
        .await
        .expect("connecting to a live daemon socket succeeds");
        within(
            "Connection::initialize",
            conn.initialize(
                ClientInfo {
                    kind: ClientKind::Gui,
                    app_version: env!("CARGO_PKG_VERSION").to_string(),
                },
                Identity {
                    data_dir: self.root().to_path_buf(),
                    config_dir: self.root().to_path_buf(),
                },
                &[],
                &[],
            ),
        )
        .await
        .expect("a compatible handshake succeeds");
        conn
    }
}

async fn within<F, T>(what: &str, future: F) -> T
where
    F: std::future::Future<Output = T>,
{
    match tokio::time::timeout(DEADLINE, future).await {
        Ok(value) => value,
        Err(_) => panic!("{what} did not answer within {DEADLINE:?}"),
    }
}

async fn call(conn: &mut Connection, method: &str, params: Value) -> Value {
    within(method, conn.call(method, params))
        .await
        .unwrap_or_else(|e| panic!("{method} failed: {e:?}"))
}

async fn call_err(conn: &mut Connection, method: &str, params: Value) -> RpcError {
    let error = within(method, conn.call(method, params))
        .await
        .expect_err("this call must be refused");
    match error {
        ClientError::Rpc(error) => error,
        other => panic!("{method}: expected a typed RPC error, got {other:?}"),
    }
}

async fn created(conn: &mut Connection, method: &str, params: Value) -> DraftCreated {
    serde_json::from_value(call(conn, method, params).await).expect("a DraftCreated")
}

/// The body of the draft file a writer answered with.
fn body_of(created: &DraftCreated) -> String {
    parse_email_draft(Path::new(&created.path))
        .expect("the written draft parses")
        .body_markdown
}

// ---------------------------------------------------------------------------
// 1. A signature for a reply and a forward
// ---------------------------------------------------------------------------

/// `draft.reply` and `draft.forward` take the `signature` and `no_signature`
/// `draft.create` takes, so the forward wizard's signature select reaches the
/// file: a named signature is spliced in its sentinels, and `no_signature`
/// leaves the body without one.
#[tokio::test]
async fn a_reply_and_a_forward_carry_the_signature_they_name_or_none() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let source = json!({"selector": support::read_fixture::BERICHT});

    let reply = created(
        &mut conn,
        "draft.reply",
        json!({"account": fixture::ACCOUNT, "source": source, "signature": SIGNATURE}),
    )
    .await;
    let body = body_of(&reply);
    assert!(body.contains(SIG_START), "the block is spliced: {body}");
    assert!(body.contains(SIGNATURE_LINE), "the named signature: {body}");

    let forward = created(
        &mut conn,
        "draft.forward",
        json!({"account": fixture::ACCOUNT, "source": source, "signature": SIGNATURE}),
    )
    .await;
    assert!(body_of(&forward).contains(SIGNATURE_LINE));

    let bare = created(
        &mut conn,
        "draft.forward",
        json!({"account": fixture::ACCOUNT, "source": source, "no_signature": true}),
    )
    .await;
    let body = body_of(&bare);
    assert!(
        !body.contains(SIG_START),
        "no_signature splices none: {body}"
    );
    assert!(!body.contains(SIGNATURE_LINE));
}

// ---------------------------------------------------------------------------
// 2. A body and the recipients on draft.create
// ---------------------------------------------------------------------------

/// `draft.create` takes the compose wizard's inline body and its `headers`,
/// so the new draft is written whole in one call: the recipients and the
/// subject in the frontmatter, the body above the signature.
#[tokio::test]
async fn a_new_draft_is_written_with_its_body_and_its_headers() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;

    let draft = created(
        &mut conn,
        "draft.create",
        json!({
            "account": fixture::ACCOUNT,
            "name": "mit-text",
            "signature": SIGNATURE,
            "body": "Kurze Frage:\nmorgen um zehn?\n",
            "headers": {"to": "robin@example.com", "cc": "", "bcc": "chef@example.com", "subject": "Termin"},
        }),
    )
    .await;
    let parsed = parse_email_draft(Path::new(&draft.path)).expect("it parses");
    assert_eq!(parsed.frontmatter.to.as_deref(), Some("robin@example.com"));
    assert_eq!(parsed.frontmatter.bcc.as_deref(), Some("chef@example.com"));
    assert_eq!(parsed.frontmatter.subject, "Termin");
    let body = parsed.body_markdown;
    let text = body.find("morgen um zehn?").expect("the body is written");
    let signature = body.find(SIGNATURE_LINE).expect("the signature is spliced");
    assert!(
        text < signature,
        "the body sits above the signature: {body}"
    );
    // The signature it was written with is named in the frontmatter, so a
    // later header edit preselects it rather than the account default.
    assert_eq!(parsed.frontmatter.signature.as_deref(), Some(SIGNATURE));

    // Absent, both leave the skeleton `mp draft new` has always written.
    let bare = created(
        &mut conn,
        "draft.create",
        json!({"account": fixture::ACCOUNT, "name": "leer", "no_signature": true}),
    )
    .await;
    let parsed = parse_email_draft(Path::new(&bare.path)).expect("it parses");
    assert_eq!(parsed.frontmatter.to, None);
    assert_eq!(parsed.body_markdown.trim(), "");
    assert_eq!(parsed.frontmatter.signature, None, "no signature, no name");

    // A partial override is refused before anything is written.
    let refused = call_err(
        &mut conn,
        "draft.create",
        json!({"account": fixture::ACCOUNT, "name": "halb", "headers": {"to": "x@example.com"}}),
    )
    .await;
    assert_eq!(refused.code, -32602);
    assert!(!fixture::draft_path(slice.root(), fixture::ACCOUNT, "halb.md").exists());
}

// ---------------------------------------------------------------------------
// 3. Bcc on a listed draft
// ---------------------------------------------------------------------------

/// A `draft.list` row carries the `bcc:` field beside `to` and `cc`, so a
/// recipients dialog fills all three from the row it lists; a draft that
/// blind-copies nobody lists `null`.
#[tokio::test]
async fn a_listed_draft_carries_its_bcc() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let draft = created(
        &mut conn,
        "draft.create",
        json!({
            "account": fixture::ACCOUNT,
            "name": "blind",
            "headers": {"to": "robin@example.com", "cc": "", "bcc": "chef@example.com", "subject": "Blind"},
        }),
    )
    .await;

    let listing: DraftListing = serde_json::from_value(
        call(
            &mut conn,
            "draft.list",
            json!({"account": fixture::ACCOUNT}),
        )
        .await,
    )
    .expect("a DraftListing");
    let row = |id: &str| {
        listing
            .drafts
            .iter()
            .find(|row| row.id == id)
            .unwrap_or_else(|| panic!("{id} is listed"))
            .clone()
    };
    assert_eq!(row(&draft.id).bcc.as_deref(), Some("chef@example.com"));
    assert_eq!(
        row(fixture::VALID).bcc,
        None,
        "the seeded draft has an empty bcc:"
    );
}

// ---------------------------------------------------------------------------
// 4. The subject on DraftCreated
// ---------------------------------------------------------------------------

/// Every writer answers the subject the file was written with: the builder's
/// `Re:` for a reply, the override for a forward with `headers`, and `""`
/// for a bare skeleton.
#[tokio::test]
async fn a_created_draft_names_the_subject_it_was_written_with() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let source = json!({"selector": support::read_fixture::BERICHT});

    let reply = created(
        &mut conn,
        "draft.reply",
        json!({"account": fixture::ACCOUNT, "source": source}),
    )
    .await;
    assert_eq!(reply.subject, "Re: Bericht über Anträge");

    let forward = created(
        &mut conn,
        "draft.forward",
        json!({
            "account": fixture::ACCOUNT,
            "source": source,
            "headers": {"to": "x@example.com", "cc": "", "bcc": "", "subject": "Zur Info"},
        }),
    )
    .await;
    assert_eq!(forward.subject, "Zur Info");

    let bare = created(
        &mut conn,
        "draft.create",
        json!({"account": fixture::ACCOUNT, "name": "ohne"}),
    )
    .await;
    assert_eq!(bare.subject, "");
}

// ---------------------------------------------------------------------------
// 5. A refusal's data
// ---------------------------------------------------------------------------

/// `draft.approve` on the draft file `stem` names, once the watcher announced
/// it: a file with no id is announced under its stem once the first poll
/// settled, and until then the stem resolves to nothing (`-32602`).
async fn approval_refused(conn: &mut Connection, stem: &str) -> RpcError {
    for _ in 0..100 {
        let error = call_err(
            conn,
            "draft.approve",
            json!({"account": fixture::ACCOUNT, "id": stem}),
        )
        .await;
        if error.code != -32602 {
            return error;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the watcher never announced {stem}");
}

/// `draft.approve` on a file that will not parse refuses with `-32010` and
/// the `draft.invalid` payload as its `data`: the file and the parser's
/// diagnostics, which a client renders instead of rebuilding them from a
/// listing (`mp_client::session::refusal` keeps it on the blocking path).
///
/// The message leads with the diagnostic's line, once: the TUI prints only
/// the message, and so does the desktop for a refusal without a payload, so
/// the prefix is the one place such a client reads the line from.
#[tokio::test]
async fn an_unparseable_draft_is_refused_with_its_payload() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let stem = fixture::UNPARSEABLE_FILE.trim_end_matches(".md");
    let refused = approval_refused(&mut conn, stem).await;
    assert_eq!(refused.code, -32010);
    // The quote opened on the file's fourth line, `subject: "Ohne Ende`, is
    // never closed, so the scalar runs on into `status: draft`, a line less
    // indented than a continuation must be; the parser names the line the
    // scalar starts on.
    assert_eq!(
        refused.message,
        "line 4: Failed to parse frontmatter: invalid indentation in quoted scalar"
    );
    assert_eq!(
        refused.message.matches("line 4").count(),
        1,
        "the line is named once: {}",
        refused.message
    );
    let payload: mp_protocol::events::DraftInvalid =
        serde_json::from_value(refused.data.expect("the refusal carries data"))
            .expect("the data is the draft.invalid payload");
    assert_eq!(payload.id, stem);
    assert!(payload.path.ends_with(fixture::UNPARSEABLE_FILE));
    assert_eq!(payload.diagnostics[0].line, Some(4), "{payload:?}");
}

/// A key written twice is refused through the same `-32010` path with a
/// message that names the key and leads with the line of its second copy,
/// once, rather than the line its mapping starts on.
#[tokio::test]
async fn a_draft_with_a_key_written_twice_is_refused_at_its_second_copy() {
    let slice = Slice::start();
    std::fs::write(
        fixture::draft_path(slice.root(), fixture::ACCOUNT, "doppelt.md"),
        "---\n\
         id: e0000000000000d2\n\
         to: robin@example.com\n\
         attachments:\n  - /tmp/a.pdf\n\
         subject: Angebot\n\
         attachments:\n  - /tmp/b.pdf\n\
         ---\n\
         \n\
         Body.\n",
    )
    .expect("write the draft");
    let mut conn = slice.connect().await;
    let refused = approval_refused(&mut conn, "doppelt").await;
    assert_eq!(refused.code, -32010);
    // The second `attachments:` stands on the file's seventh line.
    assert_eq!(
        refused.message,
        "line 7: Failed to parse frontmatter: the key \"attachments\" is written more \
         than once"
    );
    assert_eq!(
        refused.message.matches("line 7").count(),
        1,
        "the line is named once: {}",
        refused.message
    );
    let payload: mp_protocol::events::DraftInvalid =
        serde_json::from_value(refused.data.expect("the refusal carries data"))
            .expect("the data is the draft.invalid payload");
    assert_eq!(payload.diagnostics[0].line, Some(7), "{payload:?}");
}

// ---------------------------------------------------------------------------
// 7. signature.list
// ---------------------------------------------------------------------------

/// `signature.list` answers the signature names, sorted, and the account's
/// default, for any configured account; an unknown one is `-32005`.
#[tokio::test]
async fn signature_list_answers_the_names_and_the_default() {
    let slice = Slice::start();
    std::fs::write(slice.root().join("signatures/lang.md"), "Lang\n").expect("a second file");
    let mut conn = slice.connect().await;

    let listing: mp_protocol::signature::SignatureListing = serde_json::from_value(
        call(
            &mut conn,
            "signature.list",
            json!({"account": fixture::ACCOUNT}),
        )
        .await,
    )
    .expect("a SignatureListing");
    assert_eq!(listing.account, fixture::ACCOUNT);
    assert_eq!(listing.names, vec!["kurz".to_string(), "lang".to_string()]);
    assert_eq!(listing.default, None, "the fixture records no default");

    let storeless = call(
        &mut conn,
        "signature.list",
        json!({"account": fixture::STORELESS_ACCOUNT}),
    )
    .await;
    assert_eq!(storeless["names"], json!(["kurz", "lang"]));

    let unknown = call_err(
        &mut conn,
        "signature.list",
        json!({"account": fixture::UNKNOWN_ACCOUNT}),
    )
    .await;
    assert_eq!(unknown.code, -32005);
}

// ---------------------------------------------------------------------------
// 8. A draft's attachments
// ---------------------------------------------------------------------------

/// `draft.attach` appends a file after the TUI prompt's checks,
/// `draft.attachments` lists the entries resolved, and `draft.detach` removes
/// one by index and leaves the file; each answers the list as it is now.
#[tokio::test]
async fn a_draft_attaches_lists_and_detaches_its_files() {
    let slice = Slice::start();
    let files = slice.root().join("files");
    std::fs::create_dir_all(&files).expect("a files dir");
    let (a, b) = (files.join("a.pdf"), files.join("b.pdf"));
    std::fs::write(&a, b"a").expect("a");
    std::fs::write(&b, b"b").expect("b");
    let mut conn = slice.connect().await;
    let id = json!({"account": fixture::ACCOUNT, "id": fixture::VALID});
    let with = |extra: Value| {
        let mut params = id.clone();
        for (k, v) in extra.as_object().expect("an object") {
            params[k] = v.clone();
        }
        params
    };
    let list = |value: Value| -> mp_protocol::draft::DraftAttachments {
        serde_json::from_value(value).expect("DraftAttachments")
    };

    let empty = list(call(&mut conn, "draft.attachments", id.clone()).await);
    assert!(empty.attachments.is_empty());
    assert!(empty.path.ends_with("angebot.md"));

    list(
        call(
            &mut conn,
            "draft.attach",
            with(json!({"path": a.display().to_string()})),
        )
        .await,
    );
    let two = list(
        call(
            &mut conn,
            "draft.attach",
            with(json!({"path": format!(" {} ", b.display())})),
        )
        .await,
    );
    let entries: Vec<&str> = two.attachments.iter().map(|e| e.entry.as_str()).collect();
    assert_eq!(
        entries,
        vec![a.display().to_string(), b.display().to_string()]
    );
    assert!(two.attachments.iter().all(|e| e.exists));
    assert_eq!(two.attachments[1].index, 1);

    let twice = call_err(
        &mut conn,
        "draft.attach",
        with(json!({"path": a.display().to_string()})),
    )
    .await;
    assert_eq!(twice.code, -32602);
    assert!(
        twice.message.ends_with("is already attached"),
        "{}",
        twice.message
    );
    let missing = call_err(
        &mut conn,
        "draft.attach",
        with(json!({"path": files.join("nope.pdf").display().to_string()})),
    )
    .await;
    assert!(
        missing.message.starts_with("No such file"),
        "{}",
        missing.message
    );

    let one = list(call(&mut conn, "draft.detach", with(json!({"index": 0}))).await);
    let entries: Vec<&str> = one.attachments.iter().map(|e| e.entry.as_str()).collect();
    assert_eq!(entries, vec![b.display().to_string()]);
    assert!(a.is_file(), "the file the entry named stays");
    let out_of_range = call_err(&mut conn, "draft.detach", with(json!({"index": 3}))).await;
    assert_eq!(out_of_range.code, -32602);
}

/// `draft.attachments` says which entry is a folder and lists, per entry,
/// the files its send attaches: a file entry its own path, a folder entry
/// the regular files directly inside it (sorted, dotfiles skipped), and a
/// missing entry, an empty folder or an entry empty after trimming none, so
/// the TUI's `o` and the desktop open what the send attaches without
/// resolving an entry themselves (PERSO-215).
#[tokio::test]
async fn draft_attachments_names_a_folder_and_the_files_each_entry_sends() {
    let slice = Slice::start();
    let dir = fixture::drafts_dir(slice.root(), fixture::ACCOUNT);
    std::fs::create_dir_all(dir.join("anlagen")).expect("a folder");
    std::fs::write(dir.join("anlagen/b.txt"), b"b").expect("b");
    std::fs::write(dir.join("anlagen/a.txt"), b"a").expect("a");
    std::fs::write(dir.join("anlagen/.hidden"), b"h").expect("hidden");
    std::fs::create_dir_all(dir.join("leer")).expect("an empty folder");
    std::fs::write(dir.join("brief.pdf"), b"%PDF-1.4").expect("a file");
    let id = "a0000000000000f7";
    let document = fixture::document(id, "robin@example.com", "Anlagen", "draft", "Body.\n")
        .replacen(
            "date: ",
            "attachments:\n  - \" anlagen \"\n  - brief.pdf\n  - fehlt.pdf\n  - leer\n  - \" \"\ndate: ",
            1,
        );
    std::fs::write(dir.join(format!("anlagen-{id}.md")), document).expect("write the draft");
    let mut conn = slice.connect().await;

    let listed = call(
        &mut conn,
        "draft.attachments",
        json!({"account": fixture::ACCOUNT, "id": id}),
    )
    .await;
    let at = |p: &str| dir.join(p).display().to_string();
    let rows: Vec<(bool, bool, Value)> = listed["attachments"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|a| (a["exists"] == true, a["folder"] == true, a["files"].clone()))
        .collect();
    assert_eq!(
        rows,
        vec![
            (
                true,
                true,
                json!([at("anlagen/a.txt"), at("anlagen/b.txt")])
            ),
            (true, false, json!([at("brief.pdf")])),
            (false, false, json!([])),
            (true, true, json!([])),
            (false, false, json!([])),
        ],
        "{listed:#}"
    );
}

// ---------------------------------------------------------------------------
// 9. A draft's headers
// ---------------------------------------------------------------------------

/// `draft.set_headers` is the header edit of the TUI's `ce` and the desktop's
/// recipients dialog: the fields `headers` names are rewritten, the others
/// and the body stay as they were, `splice_signature` replaces the signature
/// block with the one named, and a sent draft or an unknown id is refused.
#[tokio::test]
async fn a_drafts_headers_are_rewritten_by_the_daemon() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let draft = created(
        &mut conn,
        "draft.create",
        json!({
            "account": fixture::ACCOUNT,
            "name": "kopf",
            "no_signature": true,
            "body": "Der Text bleibt.\n",
            "headers": {"to": "a@example.com", "cc": "c@example.com", "bcc": "", "subject": "Alt"},
        }),
    )
    .await;
    let path = Path::new(&draft.path);
    let body_before = body_of(&draft);

    let location: mp_protocol::draft::DraftLocation = serde_json::from_value(
        call(
            &mut conn,
            "draft.set_headers",
            json!({
                "account": fixture::ACCOUNT,
                "id": draft.id,
                "headers": {"to": "b@example.com", "bcc": "chef@example.com"},
            }),
        )
        .await,
    )
    .expect("a DraftLocation");
    assert_eq!(location.id, draft.id);
    assert_eq!(location.path, draft.path);
    let parsed = parse_email_draft(path).expect("it parses");
    assert_eq!(parsed.frontmatter.to.as_deref(), Some("b@example.com"));
    assert_eq!(
        parsed.frontmatter.cc.as_deref(),
        Some("c@example.com"),
        "a field left out keeps its value"
    );
    assert_eq!(parsed.frontmatter.bcc.as_deref(), Some("chef@example.com"));
    assert_eq!(parsed.frontmatter.subject, "Alt");
    assert_eq!(parsed.body_markdown, body_before, "the body is untouched");

    call(
        &mut conn,
        "draft.set_headers",
        json!({
            "account": fixture::ACCOUNT,
            "id": draft.id,
            "headers": {"cc": "", "subject": "Neu"},
            "splice_signature": true,
            "signature": SIGNATURE,
        }),
    )
    .await;
    let parsed = parse_email_draft(path).expect("it parses");
    assert_eq!(parsed.frontmatter.cc, None, "an empty string clears it");
    assert_eq!(parsed.frontmatter.subject, "Neu");
    assert!(parsed.body_markdown.contains("Der Text bleibt."));
    assert!(
        parsed.body_markdown.contains(SIGNATURE_LINE),
        "the named signature is spliced: {}",
        parsed.body_markdown
    );
    assert_eq!(parsed.frontmatter.signature.as_deref(), Some(SIGNATURE));

    let unknown = call_err(
        &mut conn,
        "draft.set_headers",
        json!({"account": fixture::ACCOUNT, "id": "nope", "headers": {"to": "x@example.com"}}),
    )
    .await;
    assert_eq!(unknown.code, -32602);
    let wrong = call_err(
        &mut conn,
        "draft.set_headers",
        json!({"account": fixture::ACCOUNT, "id": draft.id, "headers": {"to": 3}}),
    )
    .await;
    assert_eq!(wrong.code, -32602);

    let text = std::fs::read_to_string(path).expect("the file");
    std::fs::write(path, text.replace("status: draft", "status: sent")).expect("mark it sent");
    let sent = call_err(
        &mut conn,
        "draft.set_headers",
        json!({"account": fixture::ACCOUNT, "id": draft.id, "headers": {"to": "x@example.com"}}),
    )
    .await;
    assert_eq!(sent.code, -32602);
    assert!(sent.message.contains("already sent"), "{}", sent.message);
}

// ---------------------------------------------------------------------------
// 10. A drafts-mirror conflict, settled by hand
// ---------------------------------------------------------------------------

/// A conflict copy beside the draft `of`, as the reconcile writes one: the
/// draft's bytes under `<stem>.conflict.md`, a fresh id and `conflict_of:`.
fn conflict_copy(of: &DraftCreated, id: &str, text: &str) -> std::path::PathBuf {
    let path = Path::new(&of.path).with_extension("conflict.md");
    let original = std::fs::read_to_string(&of.path).expect("the draft");
    std::fs::write(&path, original.replace(&body_of(of), text)).expect("the copy");
    mailypoppins::draft::mark_conflict_copy(&path, id, &of.id).expect("marked a copy");
    path
}

/// `draft.resolve` (PERSO-395) settles a conflict for either side: `server`
/// retires the conflict copy and leaves the draft, `local` retires the draft
/// and leaves the copy under its own id at the draft's name, either named by
/// the copy or by its draft. A draft with no copy is refused, and `keep`
/// takes only its two words.
#[tokio::test]
async fn a_drafts_mirror_conflict_is_resolved_by_the_daemon() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let new_draft = |name: &str| {
        json!({
            "account": fixture::ACCOUNT,
            "name": name,
            "no_signature": true,
            "body": "Server text\n",
            "headers": {"to": "a@example.com", "cc": "", "bcc": "", "subject": "Angebot"},
        })
    };
    let resolve =
        |id: &str, keep: &str| json!({"account": fixture::ACCOUNT, "id": id, "keep": keep});

    let kept = created(&mut conn, "draft.create", new_draft("konflikt")).await;
    let copy = conflict_copy(&kept, "copy-1", "Local text\n");
    let answer: mp_protocol::draft::DraftResolved =
        serde_json::from_value(call(&mut conn, "draft.resolve", resolve("copy-1", "server")).await)
            .expect("a DraftResolved");
    assert_eq!(
        (
            answer.id.as_str(),
            answer.kept.as_str(),
            answer.dropped.as_deref()
        ),
        (kept.id.as_str(), "server", Some("copy-1"))
    );
    assert_eq!(answer.path, kept.path);
    assert!(!copy.exists(), "the copy is retired");
    assert!(body_of(&kept).contains("Server text"));

    let original = created(&mut conn, "draft.create", new_draft("brief")).await;
    conflict_copy(&original, "copy-2", "Local text\n");
    let answer: mp_protocol::draft::DraftResolved = serde_json::from_value(
        call(&mut conn, "draft.resolve", resolve(&original.id, "local")).await,
    )
    .expect("a DraftResolved");
    assert_eq!(
        (
            answer.id.as_str(),
            answer.kept.as_str(),
            answer.dropped.as_deref()
        ),
        ("copy-2", "local", Some(original.id.as_str()))
    );
    assert_eq!(
        answer.path, original.path,
        "the copy takes the draft's name"
    );
    let parsed = parse_email_draft(Path::new(&answer.path)).expect("it parses");
    assert_eq!(parsed.frontmatter.id.as_deref(), Some("copy-2"));
    assert_eq!(parsed.frontmatter.conflict_of, None);
    assert!(parsed.body_markdown.contains("Local text"));

    let plain = call_err(&mut conn, "draft.resolve", resolve(&kept.id, "local")).await;
    assert_eq!(plain.code, -32602);
    assert!(
        plain.message.contains("is not in conflict"),
        "{}",
        plain.message
    );
    let word = call_err(&mut conn, "draft.resolve", resolve(&kept.id, "mine")).await;
    assert_eq!(word.code, -32602);
    assert!(word.message.contains("local or server"), "{}", word.message);
    let unknown = call_err(&mut conn, "draft.resolve", resolve("nope", "server")).await;
    assert_ne!(unknown.code, 0);
}

/// `mp draft resolve` is the CLI of `draft.resolve`: it prints the selector of
/// the draft that stays, and a draft with no conflict copy fails with the
/// daemon's refusal.
#[tokio::test]
async fn mp_draft_resolve_settles_a_conflict_through_the_daemon() {
    let slice = Slice::start();
    let mut conn = slice.connect().await;
    let kept = created(
        &mut conn,
        "draft.create",
        json!({
            "account": fixture::ACCOUNT,
            "name": "befehl",
            "no_signature": true,
            "body": "Server text\n",
            "headers": {"to": "a@example.com", "cc": "", "bcc": "", "subject": "Befehl"},
        }),
    )
    .await;
    let copy = conflict_copy(&kept, "copy-cli", "Local text\n");
    let copy_selector = format!("mp://{}/drafts/copy-cli", fixture::ACCOUNT);

    let out = slice
        .daemon
        .mp_routed(&["draft", "resolve", &copy_selector, "--keep", "server"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), kept.selector);
    assert!(!copy.exists(), "the copy is retired");

    let out = slice
        .daemon
        .mp_routed(&["draft", "resolve", &kept.selector, "--keep", "local"]);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("is not in conflict"), "{stderr}");
}
