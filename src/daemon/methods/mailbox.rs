//! `mailbox.list`: one account's sidebar hierarchy, with the counts the TUI
//! sidebar shows (P3a-U8).
//!
//! The hierarchy is [`crate::catalogue::sidebar`]'s, the same one the
//! bootstrap snapshot's `mailboxes` map carries, so the daemon cannot disagree
//! with itself about which mailboxes an account has, in which order, under
//! which role, slug, label, server name and policy (#0141). The Drafts mailbox is listed here and excluded from
//! `message.list`, exactly as the sidebar lists it and the message listing
//! refuses it.
//!
//! The three counts, and where each comes from:
//!
//! - `total` is the grouped store query's, one open and one
//!   [`read::mailbox_read_counts`] for the whole account, with the Drafts row
//!   counted from the draft index instead: drafts are not `messages` rows, so a
//!   grouped query cannot see them. A `status-only` folder reports the counts
//!   the last tick's `STATUS` read from the server, since its store holds at
//!   most a tail of it.
//! - `unread` is the rows of that mailbox without `\Seen`, from the same
//!   grouped query. Drafts have no read state and report `0`.
//! - `badge` is what the sidebar prints beside the label, which is `total`
//!   today. It is a separate member because the snapshot's mailbox view already
//!   carries all three and the two shapes may not diverge.
//!
//! A [`MethodKind::Query`], refusing an unknown account with `-32005` and a
//! storeless one with `-32006`, which is what `message.list` does with the same
//! [`ready_account`](super::account::ready_account) gate.

use std::collections::HashMap;
use std::sync::Arc;

use futures::future::BoxFuture;
use serde_json::{json, Value};

use mp_protocol::RpcError;

use crate::catalogue::{sidebar, Catalogue};
use crate::config::{AccountConfig, FolderPolicy};
use crate::draft::draft_count;
use crate::notes_sync::is_notes_folder;
use crate::store::read;

use super::super::dispatch::{
    CancelToken, ClientCtx, DomainError, Method, MethodKind, MethodSpec, Outcome,
};
use super::{internal, open_secrets, server_error, string_param};

/// The family, in method-name order: the sidebar hierarchy this daemon derives
/// from the configuration and the store, and the list the *server* has.
///
/// Both are queries and both are durable, which is what a method that never
/// thought about cancellation means.
pub const MAILBOX_METHOD_SPECS: [MethodSpec; 2] = [
    MethodSpec::new("mailbox.list", MethodKind::Query, 1),
    MethodSpec::new("mailbox.list_server", MethodKind::Query, 1),
];

/// `mailbox.list` as the dispatcher serves it.
pub struct MailboxList {
    /// The live configuration, so a reload is visible to the next listing.
    pub config: Arc<crate::daemon::config::ConfigStore>,
}

impl Method for MailboxList {
    fn spec(&self) -> MethodSpec {
        MAILBOX_METHOD_SPECS[0]
    }

    fn call<'a>(
        &'a self,
        _ctx: &'a ClientCtx,
        params: Value,
        _cancel: CancelToken,
    ) -> BoxFuture<'a, Result<Outcome, DomainError>> {
        // The catalogue, the counts and the listings all borrow the account's
        // read pool, whose borrow waits while the pool is busy: the whole
        // listing runs on the blocking pool, off the runtime's thread.
        Box::pin(async move {
            let accounts = self.config.accounts();
            let answer = super::read_off_thread("mailbox.list", move || {
                match listing_reads(&params, &accounts)? {
                    None => list(&params, &accounts),
                    Some(reads) => reads.run(),
                }
            })
            .await?;
            Ok(Outcome::query(answer))
        })
    }
}

/// The `messages` member of `mailbox.list`, resolved and not yet read: the
/// listing of each selected mailbox, in sidebar order, under its label.
///
/// What `mp list-messages` needs in one request rather than a `mailbox.list`
/// and then a `message.list` per mailbox. The account gate, the catalogue and
/// the mailbox name are resolved before any listing is read, so a refusal
/// reads no store.
pub(super) struct ListingReads {
    name: String,
    reads: Vec<(String, super::message::ListRead)>,
}

/// The listings `params` asks for, or `None` when it carries no `messages`.
///
/// `messages` is an object whose `limit` is `message.list`'s; `mailbox`, read
/// only beside it, names one mailbox the way `message.list`'s does and is
/// refused in its words. Without `mailbox` every mailbox of the account but
/// Drafts is listed, which is what a listing of the whole account covers.
pub(super) fn listing_reads(
    params: &Value,
    accounts: &[AccountConfig],
) -> Result<Option<ListingReads>, RpcError> {
    let limit = match params.get("messages") {
        None | Some(Value::Null) => return Ok(None),
        Some(messages @ Value::Object(_)) => super::message::limit_param(messages)?,
        Some(_) => return Err(super::invalid_params("messages is an object")),
    };
    let name = string_param(params, "account")?;
    let wanted = match params.get("mailbox") {
        None | Some(Value::Null) => None,
        Some(Value::String(wanted)) => Some(wanted.as_str()),
        Some(_) => return Err(super::invalid_params("mailbox is a string")),
    };
    let account = super::account::ready_account(accounts, &name)?;
    // The listing of the whole account lists every mailbox the catalogue
    // holds: a catalogue that could not be read is an error, not the
    // configured mailboxes alone passed off as the account's.
    let catalogue = Catalogue::try_load(account)
        .map_err(|e| internal(format!("reading the mailboxes of {name}: {e:#}")))?;
    let mailboxes = super::message::listable(account, &catalogue);
    let selected = match wanted {
        Some(wanted) => vec![super::message::pick_listable(account, &mailboxes, wanted)?],
        None => mailboxes.iter().collect(),
    };
    let reads = selected
        .into_iter()
        .map(|row| {
            let read = super::message::ListRead::new(name.clone(), row.slug.clone(), limit);
            (row.label.clone(), read)
        })
        .collect();
    Ok(Some(ListingReads { name, reads }))
}

impl ListingReads {
    /// Read every listing, in order: `{account, listings: [{mailbox, label,
    /// total, messages}]}`, each listing `message.list`'s answer for its
    /// mailbox with the sidebar label beside it.
    pub(super) fn run(self) -> Result<Value, RpcError> {
        let listings = self
            .reads
            .into_iter()
            .map(|(label, read)| {
                let mut listing = read.run()?;
                listing["label"] = Value::String(label);
                if let Some(listing) = listing.as_object_mut() {
                    listing.remove("account");
                }
                Ok(listing)
            })
            .collect::<Result<Vec<Value>, RpcError>>()?;
        Ok(json!({"account": self.name, "listings": listings}))
    }
}

/// The `result` of `mailbox.list`.
///
/// `ignored: true` appends every folder the last listing holds that the
/// daemon ignores, as rows with policy `ignore` and no counts, after the
/// sidebar's: what `mp config show` prints so every discovered folder is
/// shown with its policy, not only the configured ones.
pub fn list(params: &Value, accounts: &[AccountConfig]) -> Result<Value, RpcError> {
    let name = string_param(params, "account")?;
    let account = super::account::ready_account(accounts, &name)?;
    let ignored = match params.get("ignored") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(ignored)) => *ignored,
        Some(_) => return Err(super::invalid_params("ignored is a boolean")),
    };

    // The hierarchy the bootstrap seeds come from too (#0141): the four fixed
    // rows, then every listed folder of the account's catalogue. The counts
    // are looked up by slug, and a mailbox the store has no rows for keeps its
    // slot at zero.
    // A store that cannot be read is an error, as the counts' read below is:
    // the configured mailboxes alone, or a Drafts row at zero, would be a
    // shorter sidebar a client shows as the whole one.
    let catalogue = Catalogue::try_load(account)
        .map_err(|e| internal(format!("reading the mailboxes of {name}: {e:#}")))?;
    let rows = sidebar(account, &catalogue);
    let counts = counts_by_mailbox(&name)?;

    let mut mailboxes: Vec<Value> = rows
        .iter()
        .map(|row| -> Result<Value, RpcError> {
            // Drafts are local files and not `messages` rows, so the grouped
            // query cannot see them: their total is the draft index's, the same
            // one the TUI sidebar prints, and they have no read state. A
            // `status-only` folder shows the server's counts.
            let (total, unread) = if row.slug == crate::selector::DRAFTS_MAILBOX {
                let drafts = draft_count(&name)
                    .map_err(|e| internal(format!("counting the drafts of {name}: {e:#}")))?;
                (drafts as u64, 0)
            } else {
                row.counts(
                    counts
                        .get(&row.slug)
                        .map(|grouped| (grouped.total as u64, grouped.unread as u64)),
                )
            };
            Ok(json!({
                "role": row.role,
                "slug": row.slug,
                "label": row.label,
                "server": row.server,
                "policy": row.policy,
                "total": total,
                "unread": unread,
                "badge": total,
            }))
        })
        .collect::<Result<_, RpcError>>()?;
    if ignored {
        mailboxes.extend(
            catalogue
                .folders
                .iter()
                .filter(|f| !f.missing && f.policy == FolderPolicy::Ignore)
                .filter(|f| !is_notes_folder(&f.server, f.delimiter.as_deref()))
                .map(|f| {
                    json!({
                        "role": "other",
                        "slug": f.key,
                        "label": f.label,
                        "server": f.server,
                        "policy": f.policy,
                        "total": 0,
                        "unread": 0,
                        "badge": 0,
                    })
                }),
        );
    }
    Ok(json!({"account": name, "mailboxes": mailboxes}))
}

/// `mailbox.list_server`: what the account's server says it holds (P4-U10).
///
/// `mp list-mailboxes`' method, and the answer a `mp config init` run against a
/// live server needs. It reads no store and takes no engine lock: what it needs
/// is credentials, so an account with no local store is served and an account
/// with no credentials is refused in the secret store's own sentence.
pub struct MailboxListServer {
    /// The live configuration, so a reload is visible to the next listing.
    pub config: Arc<crate::daemon::config::ConfigStore>,
}

impl Method for MailboxListServer {
    fn spec(&self) -> MethodSpec {
        MAILBOX_METHOD_SPECS[1]
    }

    fn call<'a>(
        &'a self,
        _ctx: &'a ClientCtx,
        params: Value,
        _cancel: CancelToken,
    ) -> BoxFuture<'a, Result<Outcome, DomainError>> {
        Box::pin(async move {
            let snapshot = self.config.snapshot();
            let name = string_param(&params, "account")?;
            let account = super::account::configured_account(&snapshot.accounts, &name)?;
            open_secrets(&name, snapshot.config.secrets_backend)?;
            list_server(account)
                .await
                .map(Outcome::query)
                .map_err(DomainError::from)
        })
    }
}

/// The `result` of `mailbox.list_server`.
///
/// `source` says which server answered, because the two transports report
/// different things about a mailbox: Graph's folder list carries the item counts
/// `mp list-mailboxes` prints, and IMAP's `LIST` carries the attributes and the
/// hierarchy delimiter but no counts at all. Every member is present on both
/// paths, `null` where the server said nothing, so a client renders from the
/// shape rather than from a transport it has to know about.
async fn list_server(account: &AccountConfig) -> Result<Value, RpcError> {
    let name = account.name.clone();
    let graph = account.auth_method == crate::config::AuthMethod::Graph;
    let listed = crate::catalogue::discover::server_listing(account)
        .await
        .map_err(|e| server_error(&name, &e))?;
    // The role and the policy the daemon would keep each folder by (#0141),
    // resolved from this very listing against the live config, so the answer
    // describes the server as it is now rather than as the last tick saw it.
    let catalogue = Catalogue::resolve(account, &listed);
    let mailboxes: Vec<Value> = listed
        .iter()
        .filter(|folder| !is_notes_folder(&folder.name, folder.delimiter.as_deref()))
        .map(|folder| {
            let resolved = catalogue
                .folders
                .iter()
                .find(|f| f.listed_as.as_deref() == Some(folder.name.as_str()));
            json!({
                "name": folder.name,
                "label": resolved.map(|f| f.label.clone()),
                "delimiter": folder.delimiter,
                "attributes": folder.attributes,
                // Graph's folder list carries both counts; `LIST` reports
                // neither, and a `STATUS` per row would turn one round trip
                // into one per mailbox.
                "total": folder.total,
                "unread": folder.unread,
                "role": resolved.and_then(|f| f.role).map(|role| role.as_str()),
                "policy": resolved.map(|f| f.policy),
                "key": resolved
                    .filter(|f| f.policy != FolderPolicy::Ignore)
                    .map(|f| f.key.clone()),
                "reason": resolved.and_then(|f| f.reason),
            })
        })
        .collect();
    let source = if graph { "graph" } else { "imap" };
    Ok(json!({"account": name, "source": source, "mailboxes": mailboxes}))
}

/// Both counts of every mailbox of one account, from one open and one grouped
/// query.
///
/// The listing itself is never materialised: counting the unread rows by
/// listing the whole account is the same answer at the cost of every envelope
/// in it, and `SUM` over the flag column is the same predicate
/// [`read::MessageRow::is_read`] applies row by row.
fn counts_by_mailbox(account: &str) -> Result<HashMap<String, read::MailboxReadCounts>, RpcError> {
    let path = crate::config::store_path(account);
    let store = crate::store::pool::read_store(&path)
        .map_err(|e| internal(format!("opening the store of {account}: {e:#}")))?;
    read::mailbox_read_counts(&store, account)
        .map_err(|e| internal(format!("counting the mailboxes of {account}: {e:#}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalogue::{listing, ListedFolder};
    use crate::config::{MailboxMapping, MailboxesConfig};
    use crate::store::Store;

    /// A read pool that stays busy past its wait makes the combined listing
    /// an error, not a listing of the configured mailboxes alone that a
    /// client would show as the whole account, and the catalogue a caller
    /// lists the account's mailboxes from an error as well.
    #[test]
    fn a_busy_read_pool_fails_the_listing_rather_than_shortening_it() {
        let _data = crate::config::test_env::TestDataDir::new();
        let account = AccountConfig {
            name: "tum".to_string(),
            ..Default::default()
        };
        crate::config::create_private_dir_all(crate::config::account_dir("tum")).unwrap();
        let store = Store::open_account("tum").unwrap();
        listing::replace(
            &store,
            "tum",
            &[ListedFolder::named("INBOX"), ListedFolder::named("Spesen")],
        )
        .unwrap();
        drop(store);
        let pool = crate::store::pool::ReadPool::open_with_wait(
            &crate::config::store_path("tum"),
            1,
            std::time::Duration::from_millis(50),
        )
        .unwrap();
        let params = json!({"account": "tum", "messages": {"limit": 5}});
        let accounts = std::slice::from_ref(&account);

        let held = pool.try_get().expect("the one connection is free");
        assert!(Catalogue::try_load(&account).is_err());
        let listed = listing_reads(&params, accounts).map(|reads| reads.is_some());
        assert!(listed.is_err(), "a busy pool listed {listed:?}");
        // A listed folder asked for by name is not refused as unknown
        // (-32602) against the configured mailboxes alone.
        let resolved = super::super::message::resolve_mailbox(&account, "Spesen");
        assert_eq!(
            resolved.map_err(|e| e.code),
            Err(-32603),
            "a busy pool is an internal error"
        );

        drop(held);
        let reads = listing_reads(&params, accounts).unwrap().unwrap();
        assert!(
            reads.reads.iter().any(|(label, _)| label == "Spesen"),
            "a free pool lists the listed folders"
        );
    }

    /// The received list both clients render never holds the server Drafts
    /// folder (#0143): its drafts reach the Drafts view through the mirror,
    /// so the one Drafts row is the local view, with no server folder.
    #[test]
    fn mailbox_list_never_serves_the_server_drafts_folder() {
        let data = tempfile::tempdir().unwrap();
        let _data = crate::config::test_env::DataDirOverride::set(data.path());
        let account = AccountConfig {
            name: "tum".to_string(),
            ..Default::default()
        };
        crate::config::create_private_dir_all(crate::config::account_dir("tum")).unwrap();
        let store = Store::open_account("tum").unwrap();
        listing::replace(
            &store,
            "tum",
            &[
                ListedFolder::named("INBOX"),
                ListedFolder::named("Drafts").with_attributes(&["\\Drafts"]),
                ListedFolder::named("Entwürfe alt"),
            ],
        )
        .unwrap();
        drop(store);
        let answer = list(&json!({"account": "tum"}), std::slice::from_ref(&account)).unwrap();
        let rows = answer["mailboxes"].as_array().unwrap();
        let drafts: Vec<&Value> = rows
            .iter()
            .filter(|row| row["label"] == "Drafts" || row["server"] == "Drafts")
            .collect();
        assert_eq!(drafts.len(), 1, "{rows:?}");
        assert_eq!(drafts[0]["role"], "drafts");
        assert_eq!(drafts[0]["server"], Value::Null);
    }

    /// `mailbox.list` serves the catalogue's sidebar (#0141): the fixed rows,
    /// then every folder the server listed, each with its server name and
    /// policy; a synced folder's counts are the store's and a counts-only
    /// folder's the server's, and an ignored one is not a row at all.
    #[test]
    fn mailbox_list_serves_every_listed_folder_with_its_policy() {
        let data = tempfile::tempdir().unwrap();
        let _data = crate::config::test_env::DataDirOverride::set(data.path());
        let account = AccountConfig {
            name: "tum".to_string(),
            mailboxes: MailboxesConfig {
                inbox: Some(MailboxMapping {
                    server: "INBOX".to_string(),
                }),
                ..Default::default()
            },
            ..Default::default()
        };
        crate::config::create_private_dir_all(crate::config::account_dir("tum")).unwrap();
        let store = Store::open_account("tum").unwrap();
        let blobs = crate::store::BlobStore::for_account("tum");
        listing::replace(
            &store,
            "tum",
            &[
                ListedFolder::named("INBOX"),
                ListedFolder::named("Spesen"),
                ListedFolder::named("Junk Email").with_attributes(&["\\Junk"]),
                ListedFolder::named("Calendar"),
                ListedFolder::named("Contacts"),
                ListedFolder::named("Tasks"),
            ],
        )
        .unwrap();
        listing::record_counts(&store, "tum", &[("Junk Email".to_string(), 120, 7)]).unwrap();
        let email = crate::parse::FetchedEmail {
            from: "a@x".into(),
            to: "me@x".into(),
            cc: None,
            reply_to: None,
            bcc: None,
            subject: "receipt".into(),
            date: "Thu, 22 Oct 2026 10:00:00 +0000".into(),
            body_text: "body".into(),
            html_body: None,
            has_attachments: false,
            server_has_attachments: None,
            message_id: Some("<r@x>".into()),
            attachments: Vec::new(),
            flags: Default::default(),
            calendar_ics: None,
            event: None,
        };
        crate::ingest::ingest_message(
            &store,
            &blobs,
            &crate::ingest::IngestInput {
                account: "tum",
                mailbox: "Spesen",
                uid: 3,
                email: &email,
                raw: None,
            },
        )
        .unwrap();
        drop(store);

        let answer = list(&json!({"account": "tum"}), std::slice::from_ref(&account)).unwrap();
        let rows: Vec<(String, String, Option<String>, String, u64, u64)> = answer["mailboxes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["slug"].as_str().unwrap().to_string(),
                    row["role"].as_str().unwrap().to_string(),
                    row["server"].as_str().map(str::to_string),
                    row["policy"].as_str().unwrap().to_string(),
                    row["total"].as_u64().unwrap(),
                    row["unread"].as_u64().unwrap(),
                )
            })
            .collect();
        let row = |slug: &str, role: &str, server: Option<&str>, policy: &str, t: u64, u: u64| {
            (
                slug.to_string(),
                role.to_string(),
                server.map(str::to_string),
                policy.to_string(),
                t,
                u,
            )
        };
        assert_eq!(
            rows,
            vec![
                row("inbox", "inbox", Some("INBOX"), "sync", 0, 0),
                row("drafts", "drafts", None, "sync", 0, 0),
                row("sent", "sent", None, "sync", 0, 0),
                row("archive", "archive", None, "sync", 0, 0),
                row(
                    "Junk Email",
                    "junk",
                    Some("Junk Email"),
                    "status-only",
                    120,
                    7
                ),
                row("Spesen", "other", Some("Spesen"), "sync", 1, 1),
            ]
        );

        // `ignored: true` adds the folders the daemon ignores, after the
        // sidebar's, which is what `mp config show` prints.
        let answer = list(
            &json!({"account": "tum", "ignored": true}),
            std::slice::from_ref(&account),
        )
        .unwrap();
        let ignored: Vec<(&str, &str)> = answer["mailboxes"]
            .as_array()
            .unwrap()
            .iter()
            .skip(rows.len())
            .map(|row| {
                (
                    row["server"].as_str().unwrap(),
                    row["policy"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            ignored,
            vec![
                ("Calendar", "ignore"),
                ("Contacts", "ignore"),
                ("Tasks", "ignore")
            ]
        );
        let refused = list(
            &json!({"account": "tum", "ignored": "yes"}),
            std::slice::from_ref(&account),
        )
        .unwrap_err();
        assert_eq!(refused.code, -32602);
    }

    /// `mailbox.list`, with and without its listings, waits for a busy read
    /// pool on the blocking pool: the runtime's one thread stays free for the
    /// task beside it, and the listing answers the pool's error.
    #[test]
    fn a_mailbox_listing_waits_for_a_busy_pool_off_the_runtime_thread() {
        use super::super::pooled;
        let listings = [
            json!({"account": "alice"}),
            json!({"account": "alice", "messages": {"limit": 5}}),
        ];
        for params in listings {
            let shown = params.to_string();
            let (ran, answer) = pooled::while_busy(move || async move {
                let method = MailboxList {
                    config: pooled::config(vec![AccountConfig {
                        name: "alice".to_string(),
                        ..Default::default()
                    }]),
                };
                method
                    .call(&pooled::ctx(), params, CancelToken::new())
                    .await
                    .map(|_| ())
            });
            assert!(ran, "{shown} held the runtime's thread while it waited");
            assert_eq!(
                answer.map_err(|e| e.code()),
                Err(-32603),
                "{shown} on a busy pool"
            );
        }
    }
}
