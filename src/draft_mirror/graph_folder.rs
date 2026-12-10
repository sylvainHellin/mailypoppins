//! The server Drafts folder of a Graph account (#0143 slice 3, PERSO-182):
//! the [`DraftsFolder`] the push, the reconcile and the send guard run
//! against when the account uses Microsoft Graph, so they run unchanged.
//!
//! A Graph draft is an immutable id and a `changeKey`, which every edit
//! changes, Outlook's edits in place included. The folder names each
//! `(id, changeKey)` it sees by a key from the store's
//! [`graph_draft_versions`] table, minted in increasing order, so a key
//! behaves as the trait's UIDs do: a new copy or an edit anywhere is a new,
//! higher key, and a version the folder no longer holds is a key no listing
//! shows. The UIDVALIDITY is [`GRAPH_UIDVALIDITY`], since the keys never
//! restart while the table lives, and a store rebuild drops the table with
//! the `draft_sync` rows that name its keys.
//!
//! - A push creates a new copy from MIME and removes the old one for good
//!   (`permanentDelete`), as an IMAP push APPENDs and expunges: the copy
//!   carries the draft file in `X-Mailypoppins-Draft-Source` headers, which
//!   Graph sets only when it creates an item, so a `PATCH` would leave a
//!   patched copy carrying the previous file.
//!   A copy above what one request takes is created without its largest
//!   attachments, which are then added one request each, as a staged send
//!   adds them (PERSO-326). Until the last one is in, the copy is recorded
//!   as being built ([`graph_draft_versions::begin_build`]) and is keyed
//!   only with the `changeKey` it ends with; a build a crash or a failed
//!   upload left behind is removed by the next listing or lookup, which run
//!   under the account's turn as every push does, so no build is in flight
//!   then.
//! - A removal removes exactly the version it names, as `UID EXPUNGE` does
//!   one UID: it reads the draft's `changeKey` first and leaves a draft
//!   Outlook saved over since, then sends `permanentDelete` with
//!   `If-Match: W/"<changeKey>"`, a 412 meaning a save landed in between.
//!   Removing by id alone would destroy whatever the id holds now. An edit
//!   left this way beside the push's new copy is an edit of an older draft
//!   saved after that copy ([`DraftsFolder::concurrent_edit`]), and the
//!   reconcile keeps the local text as a conflict copy.
//! - A draft removed for good is not gone by its id: Graph keeps it in
//!   Recoverable Items/Purges, where the id still answers with a new
//!   `changeKey` and the same MIME, and a second `permanentDelete` answers
//!   403 `ErrorCannotDeleteObject` (PERSO-378). So every read of a draft by
//!   its id also asks its `parentFolderId`, and a draft outside the Drafts
//!   folder, whose id is read once per session, is gone; so is a removal
//!   answered with that 403.
//! - A claim is such a removal this call made: a copy another session
//!   removed first (404, or found in Purges) or one edited since it was
//!   found (a changed `changeKey`, 412) is not claimed.
//! - The listing leaves out a draft a Graph staged send created, which
//!   carries an outbox row's `Message-ID`, so a message on its way out is
//!   never imported as a draft.
//!
//! The requests themselves are [`crate::graph::drafts`], behind
//! [`GraphDraftsApi`] so the mirror runs offline against [`fake::FakeGraph`].

use std::future::Future;

use anyhow::{anyhow, Context, Result};
use log::{info, warn};

use super::folder::{bare_message_id, header_value, Claim, DraftsFolder, FolderInfo, ServerHead};
use crate::config::GraphConfig;
use crate::graph::drafts::{DraftRemoval, GraphDraftHead, GraphDraftVersion};
use crate::graph::{GraphClient, OutgoingAttachment};
use crate::store::{graph_draft_versions, Store};

/// The UIDVALIDITY of a Graph Drafts folder: the keys of
/// [`graph_draft_versions`] are never minted twice, so it never changes.
pub const GRAPH_UIDVALIDITY: u32 = 1;

/// The Graph requests the folder runs on: [`LiveGraphDrafts`] in the daemon,
/// [`fake::FakeGraph`] in the tests.
pub trait GraphDraftsApi {
    /// Every draft of `folder`.
    fn list(&mut self, folder: &str) -> impl Future<Output = Result<Vec<GraphDraftHead>>>;

    /// The drafts of `folder` carrying `message_id`.
    fn find(
        &mut self,
        folder: &str,
        message_id: &str,
    ) -> impl Future<Output = Result<Vec<GraphDraftHead>>>;

    /// Create a draft in Drafts from the MIME message `raw`.
    fn create(&mut self, raw: &[u8]) -> impl Future<Output = Result<GraphDraftHead>>;

    /// Add one file to the draft `id`: a POST when it is small, an upload
    /// session when it is large.
    fn add_attachment(
        &mut self,
        id: &str,
        attachment: &OutgoingAttachment,
    ) -> impl Future<Output = Result<()>>;

    /// The MIME content of the draft `id`, `None` when it is gone.
    fn mime(&mut self, id: &str) -> impl Future<Output = Result<Option<Vec<u8>>>>;

    /// The `changeKey` the item `id` holds now and the folder it sits in,
    /// `None` when no item has the id.
    fn version(&mut self, id: &str) -> impl Future<Output = Result<Option<GraphDraftVersion>>>;

    /// The id of the mailbox's Drafts folder, which a version's
    /// `parentFolderId` is compared against.
    fn drafts_folder_id(&mut self) -> impl Future<Output = Result<String>>;

    /// Remove the version `change_key` of the draft `id` for good, and no
    /// other; a draft that holds another version stays.
    fn remove(&mut self, id: &str, change_key: &str) -> impl Future<Output = Result<DraftRemoval>>;
}

/// The requests over the account's Graph client, signed in on first use
/// through [`GraphClient::new_async`], which asks the daemon's list of
/// refused logins first ([`crate::login_gate`]): a refused token fails every
/// call at once, without asking Entra again.
pub struct LiveGraphDrafts {
    config: GraphConfig,
    client: Option<GraphClient>,
}

impl LiveGraphDrafts {
    pub fn new(config: GraphConfig) -> LiveGraphDrafts {
        LiveGraphDrafts {
            config,
            client: None,
        }
    }

    async fn client(&mut self) -> Result<&GraphClient> {
        if self.client.is_none() {
            self.client = Some(GraphClient::new_async(&self.config).await?);
        }
        Ok(self.client.as_ref().expect("signed in just now"))
    }
}

impl GraphDraftsApi for LiveGraphDrafts {
    async fn list(&mut self, folder: &str) -> Result<Vec<GraphDraftHead>> {
        self.client().await?.list_drafts(folder).await
    }

    async fn find(&mut self, folder: &str, message_id: &str) -> Result<Vec<GraphDraftHead>> {
        self.client().await?.find_drafts(folder, message_id).await
    }

    async fn create(&mut self, raw: &[u8]) -> Result<GraphDraftHead> {
        self.client().await?.create_draft_copy(raw).await
    }

    async fn add_attachment(&mut self, id: &str, attachment: &OutgoingAttachment) -> Result<()> {
        self.client().await?.add_attachment(id, attachment).await
    }

    async fn mime(&mut self, id: &str) -> Result<Option<Vec<u8>>> {
        self.client().await?.draft_mime(id).await
    }

    async fn version(&mut self, id: &str) -> Result<Option<GraphDraftVersion>> {
        self.client().await?.draft_version(id).await
    }

    async fn drafts_folder_id(&mut self) -> Result<String> {
        self.client().await?.drafts_folder_id().await
    }

    async fn remove(&mut self, id: &str, change_key: &str) -> Result<DraftRemoval> {
        self.client()
            .await?
            .remove_draft_version(id, change_key)
            .await
    }
}

/// The Drafts folder of one Graph account, over `api`, keyed in `store`.
pub struct GraphDraftsFolder<'s, A> {
    store: &'s Store,
    account: String,
    api: A,
    folder: Option<String>,
    /// The id of the Drafts folder, read once on first use.
    drafts_id: Option<String>,
}

impl<'s, A: GraphDraftsApi> GraphDraftsFolder<'s, A> {
    pub fn new(store: &'s Store, account: &str, api: A) -> GraphDraftsFolder<'s, A> {
        GraphDraftsFolder {
            store,
            account: account.to_string(),
            api,
            folder: None,
            drafts_id: None,
        }
    }

    /// The `changeKey` the draft `id` holds now, `None` when it is gone: no
    /// item has the id, or the item left Drafts. A draft removed for good
    /// keeps answering by its id from Recoverable Items/Purges (PERSO-378),
    /// so only its folder tells it from a live one.
    async fn live_key(&mut self, id: &str) -> Result<Option<String>> {
        let Some(version) = self.api.version(id).await? else {
            return Ok(None);
        };
        let drafts = match &self.drafts_id {
            Some(drafts) => drafts.clone(),
            None => {
                let drafts = self.api.drafts_folder_id().await?;
                self.drafts_id = Some(drafts.clone());
                drafts
            }
        };
        Ok(version.live_in(&drafts))
    }

    /// The requests, for a test that looks at what the folder asked.
    #[cfg(test)]
    pub fn api(&mut self) -> &mut A {
        &mut self.api
    }

    fn folder(&self) -> Result<String> {
        self.folder
            .clone()
            .ok_or_else(|| anyhow!("the Graph drafts folder was used before it was selected"))
    }

    fn key(&self, head: &GraphDraftHead) -> Result<u32> {
        graph_draft_versions::key_of(self.store, &self.account, &head.id, &head.change_key)
    }

    /// The keys of `heads`, minted in the order the drafts were last
    /// modified, so of two versions first seen together the later edit gets
    /// the higher key; ascending.
    fn keys(&self, mut heads: Vec<GraphDraftHead>) -> Result<Vec<(u32, GraphDraftHead)>> {
        heads.sort_by(|a, b| {
            (a.last_modified.as_str(), a.id.as_str())
                .cmp(&(b.last_modified.as_str(), b.id.as_str()))
        });
        let mut keyed = heads
            .into_iter()
            .map(|head| Ok((self.key(&head)?, head)))
            .collect::<Result<Vec<_>>>()?;
        keyed.sort_by_key(|(key, _)| *key);
        Ok(keyed)
    }

    /// The version `key` names, when it is the one the folder saw last of
    /// its draft; `None` for a version an edit has superseded, which is gone
    /// from the folder as an expunged UID is.
    fn current(&self, key: u32) -> Result<Option<graph_draft_versions::Version>> {
        let Some(version) = graph_draft_versions::version(self.store, &self.account, key)? else {
            return Ok(None);
        };
        let latest =
            graph_draft_versions::latest_key(self.store, &self.account, &version.graph_id)?;
        Ok((latest == Some(key)).then_some(version))
    }

    /// Remove exactly the version `key` names, as an IMAP `UID EXPUNGE`
    /// removes exactly one UID, and say what became of it. A version an edit
    /// superseded, an Outlook save in place that landed since the folder
    /// last listed it (the draft's `changeKey` now differs) or one that lands
    /// between that read and the removal (`If-Match` answers 412) is
    /// [`DraftRemoval::OtherVersion`] and stays for the reconcile; a draft no
    /// longer there is [`DraftRemoval::Gone`].
    async fn remove_exact(&mut self, key: u32) -> Result<DraftRemoval> {
        let Some(version) = graph_draft_versions::version(self.store, &self.account, key)? else {
            return Ok(DraftRemoval::Gone);
        };
        if self.current(key)?.is_none() {
            return Ok(DraftRemoval::OtherVersion);
        }
        let removal = match self.live_key(&version.graph_id).await? {
            None => DraftRemoval::Gone,
            Some(now) if now != version.change_key => DraftRemoval::OtherVersion,
            Some(_) => {
                self.api
                    .remove(&version.graph_id, &version.change_key)
                    .await?
            }
        };
        if removal == DraftRemoval::OtherVersion {
            info!(
                "[drafts] {}: the Graph draft {} was edited since it was listed; not removed, \
                 the reconcile reads the edit",
                self.account, version.graph_id
            );
        }
        Ok(removal)
    }

    /// Add `attachments` to the copy `created` and answer it as it ends,
    /// with the `changeKey` the last upload left. A failed upload removes the
    /// copy and fails the push, which the drain retries.
    async fn finish_copy(
        &mut self,
        created: GraphDraftHead,
        attachments: &[OutgoingAttachment],
    ) -> Result<GraphDraftHead> {
        graph_draft_versions::begin_build(self.store, &self.account, &created.id)?;
        let mut uploaded = Ok(());
        for attachment in attachments {
            uploaded = self.api.add_attachment(&created.id, attachment).await;
            if uploaded.is_err() {
                break;
            }
        }
        let version = match uploaded {
            Ok(()) => self.live_key(&created.id).await,
            Err(e) => Err(e),
        };
        match version {
            Ok(Some(change_key)) => {
                graph_draft_versions::end_build(self.store, &self.account, &created.id)?;
                info!(
                    "[drafts] {}: created the Graph copy {} with {} attachment(s) added one \
                     request each",
                    self.account,
                    created.id,
                    attachments.len()
                );
                Ok(GraphDraftHead {
                    change_key,
                    ..created
                })
            }
            Ok(None) => {
                graph_draft_versions::end_build(self.store, &self.account, &created.id)?;
                Err(anyhow!(
                    "the Graph copy {} went from Drafts while its attachments were added",
                    created.id
                ))
            }
            Err(e) => {
                self.discard_build(&created.id).await;
                Err(e.context("adding the attachments to the Graph draft copy"))
            }
        }
    }

    /// Remove the copy `id` a build left unfinished, and forget the build
    /// once it is gone; a removal that fails leaves both for the next try.
    async fn discard_build(&mut self, id: &str) {
        let removal = match self.live_key(id).await {
            Ok(None) => Ok(DraftRemoval::Gone),
            Ok(Some(change_key)) => self.api.remove(id, &change_key).await,
            Err(e) => Err(e),
        };
        let forgotten = match removal {
            Ok(DraftRemoval::OtherVersion) => {
                warn!(
                    "[drafts] {}: the unfinished Graph copy {id} changed while it was removed; \
                     trying again at the next listing",
                    self.account
                );
                return;
            }
            Ok(_) => graph_draft_versions::end_build(self.store, &self.account, id),
            Err(e) => Err(e),
        };
        if let Err(e) = forgotten {
            warn!(
                "[drafts] {}: could not remove the unfinished Graph copy {id}: {e:#}",
                self.account
            );
        }
    }

    /// Remove every copy a build left unfinished. Called under the
    /// account's turn, where no push is in flight, so every build recorded
    /// is one a crash or a failed removal left; its copy carries the file's
    /// mark without all of its files and must not be read as the file's own.
    async fn clear_builds(&mut self) -> Result<()> {
        for id in graph_draft_versions::builds(self.store, &self.account)? {
            info!(
                "[drafts] {}: removing the Graph copy {id}, whose attachments were not all added",
                self.account
            );
            self.discard_build(&id).await;
        }
        Ok(())
    }

    /// Whether `message_id` is a message a Graph send of this account has
    /// queued, whose staged draft sits in Drafts until `/send` moves it.
    fn staged_send(&self, message_id: &str) -> Result<bool> {
        let bare = bare_message_id(message_id);
        for spelling in [format!("<{bare}>"), bare.to_string()] {
            if crate::outbox::load_by_message_id(self.store, &self.account, &spelling)?.is_some() {
                return Ok(true);
            }
        }
        Ok(crate::outbox::server_cleanups(self.store, &self.account)?
            .iter()
            .any(|cleanup| bare_message_id(&cleanup.message_id) == bare))
    }
}

/// A header value on one line.
fn one_line(value: &str) -> String {
    value.replace(['\r', '\n'], " ").trim().to_string()
}

/// `text` as a header value: as it is when it is ASCII, an RFC 2047 encoded
/// word otherwise, which the reconcile's header parse decodes.
fn encoded(text: &str) -> String {
    let text = one_line(text);
    if text.is_ascii() {
        return text;
    }
    use base64::Engine;
    format!(
        "=?UTF-8?B?{}?=",
        base64::engine::general_purpose::STANDARD.encode(text.as_bytes())
    )
}

/// The header block a listing stands for: the fields of
/// [`super::folder::HEAD_FIELDS`] Graph lists, each when it has a value. The
/// draft-id marker is not among them: reading it costs a draft's whole
/// `internetMessageHeaders`, and the reconcile matches a copy by its
/// `Message-ID` first.
fn header_block(head: &GraphDraftHead) -> Vec<u8> {
    let mut block = String::new();
    let mut field = |name: &str, value: String| {
        if !value.is_empty() {
            block.push_str(&format!("{name}: {value}\r\n"));
        }
    };
    field(
        "Message-ID",
        head.internet_message_id
            .as_deref()
            .map(one_line)
            .unwrap_or_default(),
    );
    field("Subject", encoded(&head.subject));
    field("To", one_line(&head.to.join(", ")));
    field("Cc", one_line(&head.cc.join(", ")));
    field(
        "In-Reply-To",
        head.in_reply_to
            .as_deref()
            .map(one_line)
            .unwrap_or_default(),
    );
    block.push_str("\r\n");
    block.into_bytes()
}

impl<A: GraphDraftsApi> DraftsFolder for GraphDraftsFolder<'_, A> {
    /// Name the folder; nothing is asked of Graph until a call needs it.
    async fn select(&mut self, mailbox: &str) -> Result<FolderInfo> {
        self.folder = Some(mailbox.to_string());
        Ok(FolderInfo {
            uidvalidity: GRAPH_UIDVALIDITY,
            uidplus: true,
        })
    }

    /// Create the copy and key it. Graph keeps the `Message-ID` of a message
    /// created from MIME, which is what links the copy to its draft; a copy
    /// it gave one of its own could never be found again, so it is removed
    /// and the push fails.
    async fn append(&mut self, raw: &[u8]) -> Result<Option<u32>> {
        let (body, attachments) = match crate::graph::drafts::copy_too_large(raw) {
            None => (raw.to_vec(), Vec::new()),
            Some(refused) => match crate::send::graph_submit::strip_attachments(raw)? {
                Some(split) => split,
                None => return Err(refused),
            },
        };
        let created = self.api.create(&body).await?;
        let wanted = header_value(raw, "Message-ID").unwrap_or_default();
        let kept = created
            .internet_message_id
            .as_deref()
            .is_some_and(|mid| bare_message_id(mid) == bare_message_id(&wanted));
        if !kept {
            if let Err(e) = self.api.remove(&created.id, &created.change_key).await {
                warn!(
                    "[drafts] could not remove the Graph copy {} that lost its Message-ID: {e:#}",
                    created.id
                );
            }
            return Err(anyhow!(
                "Graph gave the draft copy {wanted} the Message-ID {}, so the mirror could not \
                 find it again; the copy was removed",
                created.internet_message_id.as_deref().unwrap_or("(none)")
            ));
        }
        let created = if attachments.is_empty() {
            created
        } else {
            self.finish_copy(created, &attachments).await?
        };
        Ok(Some(self.key(&created)?))
    }

    async fn uids_of(&mut self, message_id: &str) -> Result<Vec<u32>> {
        self.clear_builds().await?;
        let folder = self.folder()?;
        let wanted = bare_message_id(message_id).to_string();
        let found = self.api.find(&folder, message_id).await?;
        // `$filter` compares as Graph does; the exact id is compared here.
        let found = found
            .into_iter()
            .filter(|head| {
                head.internet_message_id
                    .as_deref()
                    .is_some_and(|mid| bare_message_id(mid) == wanted)
            })
            .collect();
        Ok(self.keys(found)?.into_iter().map(|(key, _)| key).collect())
    }

    /// Remove exactly the versions `keys` names ([`Self::remove_exact`]): a
    /// version gone already is removed already, and one an edit superseded
    /// stays with its edit.
    async fn delete(&mut self, keys: &[u32]) -> Result<()> {
        for &key in keys {
            self.remove_exact(key).await?;
        }
        Ok(())
    }

    /// Remove exactly the versions `keys` names, answering those this call
    /// removed and those left because they were edited since they were
    /// found, which the send guard refuses as a draft changed elsewhere. A
    /// copy another session removed first is in neither list, which the
    /// guard refuses as an unknown outcome.
    async fn claim(&mut self, keys: &[u32]) -> Result<Claim> {
        let mut claim = Claim::default();
        for &key in keys {
            match self.remove_exact(key).await? {
                DraftRemoval::Removed => claim.removed.push(key),
                DraftRemoval::OtherVersion => claim.edited.push(key),
                DraftRemoval::Gone => {}
            }
        }
        claim.removed.sort_unstable();
        claim.edited.sort_unstable();
        Ok(claim)
    }

    /// Every draft of the folder, keyed, by the headers a listing carries;
    /// then every version no longer listed is forgotten. A staged send's
    /// draft and a note's message on its way to the notes folder
    /// ([`crate::notes_sync`]) are left out, and a copy a build left
    /// unfinished is removed first.
    async fn heads(&mut self) -> Result<Vec<ServerHead>> {
        self.clear_builds().await?;
        let folder = self.folder()?;
        let listed = self.api.list(&folder).await?;
        let keyed = self.keys(listed)?;
        let all: Vec<u32> = keyed.iter().map(|(key, _)| *key).collect();
        graph_draft_versions::prune(self.store, &self.account, &all)
            .context("forgetting the Graph draft versions no longer listed")?;
        let mut heads = Vec::new();
        for (key, head) in keyed {
            if let Some(mid) = &head.internet_message_id {
                if crate::notes_sync::wire::is_note(mid) || self.staged_send(mid)? {
                    continue;
                }
            }
            heads.push(ServerHead {
                uid: key,
                header: header_block(&head),
            });
        }
        Ok(heads)
    }

    /// An edit in place of a draft that appeared before the copy `linked`,
    /// saved after `linked` was written: an Outlook save of the old copy
    /// that landed while a push replaced it, and that the push's exact
    /// removal left in place.
    fn concurrent_edit(&self, linked: u32, newer: u32) -> Result<bool> {
        let (Some(linked), Some(newer)) = (
            graph_draft_versions::version(self.store, &self.account, linked)?,
            graph_draft_versions::version(self.store, &self.account, newer)?,
        ) else {
            return Ok(false);
        };
        Ok(newer.graph_id != linked.graph_id
            && newer.item_key < linked.item_key
            && newer.key > linked.key)
    }

    /// The bytes of the version `key` names, `None` when it is gone. The
    /// draft is asked where it sits after its MIME is read: an item removed
    /// for good still answers its bytes from Purges (PERSO-378).
    async fn fetch(&mut self, key: u32) -> Result<Option<Vec<u8>>> {
        let Some(version) = self.current(key)? else {
            return Ok(None);
        };
        let Some(raw) = self.api.mime(&version.graph_id).await? else {
            return Ok(None);
        };
        Ok(self
            .live_key(&version.graph_id)
            .await?
            .is_some()
            .then_some(raw))
    }
}

/// An in-memory Graph mailbox's Drafts folder for the mirror's tests: drafts
/// created from MIME, edited in place, removed, and switches that make it
/// behave as the cases need.
///
/// A removed item stays, as on the server (PERSO-378): its immutable id
/// keeps answering 200, with a new `changeKey`, its MIME and a
/// `parentFolderId` outside Drafts, and a second `permanentDelete` of it
/// answers 403 `ErrorCannotDeleteObject`.
#[cfg(test)]
pub mod fake {
    use super::*;

    /// The id of the fake mailbox's Drafts folder.
    pub const DRAFTS_ID: &str = "AAMk-folder-drafts";
    /// Recoverable Items/Purges, where `permanentDelete` leaves an item.
    pub const PURGES_ID: &str = "AAMk-folder-purges";
    /// Deleted Items, where a delete in Outlook moves a draft.
    pub const DELETED_ID: &str = "AAMk-folder-deleted";

    /// What Graph answers a `permanentDelete` of an item already in Purges.
    const CANNOT_DELETE: &str =
        r#"{"error":{"code":"ErrorCannotDeleteObject","message":"Object cannot be deleted."}}"#;

    /// One item of the fake mailbox.
    #[derive(Clone, Debug)]
    pub struct Item {
        pub id: String,
        /// Bumped by every edit and every move.
        pub version: u32,
        pub raw: Vec<u8>,
        /// The names of the files added to it one request each.
        pub attachments: Vec<String>,
        pub is_draft: bool,
        /// When it was last modified, on the fake's clock.
        pub modified: u32,
        /// The id of the folder it sits in, [`DRAFTS_ID`] for a draft of
        /// the Drafts folder.
        pub folder: String,
    }

    #[derive(Debug, Default)]
    pub struct FakeGraph {
        pub items: Vec<Item>,
        next_id: u32,
        clock: u32,
        /// `create`, `remove <id>`, in order.
        pub log: Vec<String>,
        /// Requests made, of any kind.
        pub requests: usize,
        /// Graph gives a created draft a `Message-ID` of its own.
        pub rewrites_message_id: bool,
        /// Another session removes what a `remove` names just before it: mp
        /// on the other machine claiming the same copy.
        pub removed_elsewhere: bool,
        /// Every call fails as the login gate fails a refused token.
        pub refused: bool,
        /// Every call fails as an unreachable server does.
        pub unreachable: bool,
        /// Outlook saves these bytes over the item the next removal names,
        /// just before the removal reaches the server.
        pub edit_before_remove: Option<Vec<u8>>,
        /// Outlook saves these bytes over the item the next change-key read
        /// names, just before the read: a save that landed while a push
        /// uploaded its new copy.
        pub edit_before_read: Option<Vec<u8>>,
        /// Another session removes for good the item the next change-key
        /// read names, just before the read.
        pub purge_before_read: bool,
        /// Another session removes for good the item the next MIME read
        /// names, just before the read.
        pub purge_before_mime: bool,
        /// The next removal fails before it reaches the item, as a 503 or a
        /// lost connection does: nothing is removed.
        pub fail_next_remove: bool,
        /// The next removal removes the item and then fails, as an answer
        /// lost on its way back does.
        pub lose_next_remove_answer: bool,
        /// The next upload of an attachment fails, as a dropped upload
        /// session does.
        pub fail_next_attachment: bool,
    }

    impl FakeGraph {
        fn tick(&mut self) -> u32 {
            self.clock += 1;
            self.clock
        }

        fn check(&mut self) -> Result<()> {
            if self.refused {
                return Err(crate::login_gate::LoginRejected::new(
                    mp_protocol::account::RejectedLogin::Graph,
                    "invalid_grant: the refresh token was revoked".to_string(),
                )
                .into());
            }
            if self.unreachable {
                return Err(anyhow!("graph.microsoft.com did not answer"));
            }
            self.requests += 1;
            Ok(())
        }

        /// Put a draft in the folder as Outlook would, returning its id.
        pub fn put(&mut self, raw: &[u8]) -> String {
            self.next_id += 1;
            let id = format!("AAMk-{}", self.next_id);
            let modified = self.tick();
            self.items.push(Item {
                id: id.clone(),
                version: 1,
                raw: raw.to_vec(),
                attachments: Vec::new(),
                is_draft: true,
                modified,
                folder: DRAFTS_ID.to_string(),
            });
            id
        }

        /// Edit the draft `id` in place, as Outlook does: same id, new
        /// version.
        pub fn edit(&mut self, id: &str, raw: &[u8]) {
            let modified = self.tick();
            let item = self
                .items
                .iter_mut()
                .find(|item| item.id == id)
                .expect("the draft to edit");
            item.raw = raw.to_vec();
            item.version += 1;
            item.modified = modified;
        }

        /// Move the draft `id` out of Drafts, as a delete in Outlook does:
        /// it goes to Deleted Items, where its id keeps answering.
        pub fn drop_item(&mut self, id: &str) {
            self.move_item(id, DELETED_ID);
        }

        /// Remove the draft `id` for good, as a `permanentDelete` from
        /// another session does: it goes to Recoverable Items/Purges, where
        /// its id keeps answering.
        pub fn purge(&mut self, id: &str) {
            self.move_item(id, PURGES_ID);
        }

        /// Move the item `id` to `folder`, which gives it a new version.
        fn move_item(&mut self, id: &str, folder: &str) {
            let modified = self.tick();
            if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
                item.folder = folder.to_string();
                item.version += 1;
                item.modified = modified;
            }
        }

        /// The drafts of the Drafts folder.
        pub fn drafts(&self) -> Vec<&Item> {
            self.items
                .iter()
                .filter(|item| item.is_draft && item.folder == DRAFTS_ID)
                .collect()
        }

        fn head(item: &Item) -> GraphDraftHead {
            let addresses = |name: &str| -> Vec<String> {
                header_value(&item.raw, name)
                    .and_then(|value| mailparse::addrparse(&value).ok())
                    .map(|list| {
                        list.iter()
                            .filter_map(|addr| match addr {
                                mailparse::MailAddr::Single(info) => Some(info.addr.clone()),
                                mailparse::MailAddr::Group(_) => None,
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            GraphDraftHead {
                id: item.id.clone(),
                change_key: format!("ck{}", item.version),
                internet_message_id: header_value(&item.raw, "Message-ID"),
                subject: header_value(&item.raw, "Subject").unwrap_or_default(),
                to: addresses("To"),
                cc: addresses("Cc"),
                in_reply_to: header_value(&item.raw, "In-Reply-To"),
                last_modified: format!("2026-11-19T00:00:{:06}Z", item.modified),
                is_draft: item.is_draft,
            }
        }
    }

    /// One fake mailbox for two machines' folders, each with its own store.
    impl<A: GraphDraftsApi> GraphDraftsApi for &mut A {
        async fn list(&mut self, folder: &str) -> Result<Vec<GraphDraftHead>> {
            (**self).list(folder).await
        }

        async fn find(&mut self, folder: &str, message_id: &str) -> Result<Vec<GraphDraftHead>> {
            (**self).find(folder, message_id).await
        }

        async fn create(&mut self, raw: &[u8]) -> Result<GraphDraftHead> {
            (**self).create(raw).await
        }

        async fn add_attachment(
            &mut self,
            id: &str,
            attachment: &OutgoingAttachment,
        ) -> Result<()> {
            (**self).add_attachment(id, attachment).await
        }

        async fn mime(&mut self, id: &str) -> Result<Option<Vec<u8>>> {
            (**self).mime(id).await
        }

        async fn version(&mut self, id: &str) -> Result<Option<GraphDraftVersion>> {
            (**self).version(id).await
        }

        async fn drafts_folder_id(&mut self) -> Result<String> {
            (**self).drafts_folder_id().await
        }

        async fn remove(&mut self, id: &str, change_key: &str) -> Result<DraftRemoval> {
            (**self).remove(id, change_key).await
        }
    }

    impl GraphDraftsApi for FakeGraph {
        async fn list(&mut self, folder: &str) -> Result<Vec<GraphDraftHead>> {
            self.check()?;
            assert_eq!(folder, crate::graph::drafts::DRAFTS_FOLDER);
            Ok(self.drafts().into_iter().map(Self::head).collect())
        }

        async fn find(&mut self, folder: &str, message_id: &str) -> Result<Vec<GraphDraftHead>> {
            self.check()?;
            assert_eq!(folder, crate::graph::drafts::DRAFTS_FOLDER);
            let wanted = bare_message_id(message_id).to_string();
            Ok(self
                .drafts()
                .into_iter()
                .map(Self::head)
                .filter(|head| {
                    head.internet_message_id
                        .as_deref()
                        .is_some_and(|mid| bare_message_id(mid) == wanted)
                })
                .collect())
        }

        /// As [`GraphClient::create_draft_copy`]: a copy above one request is
        /// refused before it is posted.
        async fn create(&mut self, raw: &[u8]) -> Result<GraphDraftHead> {
            if let Some(refused) = crate::graph::drafts::copy_too_large(raw) {
                return Err(refused);
            }
            self.check()?;
            self.log.push("create".to_string());
            let raw = if self.rewrites_message_id {
                let text = String::from_utf8_lossy(raw);
                let mid = header_value(raw, "Message-ID").unwrap_or_default();
                text.replacen(&mid, "<exchange.1@eurprd.outlook.com>", 1)
                    .into_bytes()
            } else {
                raw.to_vec()
            };
            let id = self.put(&raw);
            let item = self.items.iter().find(|item| item.id == id).unwrap();
            Ok(Self::head(item))
        }

        /// Each file added is a new version of the item, as in Graph.
        async fn add_attachment(
            &mut self,
            id: &str,
            attachment: &OutgoingAttachment,
        ) -> Result<()> {
            self.check()?;
            if std::mem::take(&mut self.fail_next_attachment) {
                self.log.push(format!("attach {} failed", attachment.name));
                return Err(anyhow!("Uploading {} failed (HTTP 503)", attachment.name));
            }
            self.log.push(format!("attach {}", attachment.name));
            let modified = self.tick();
            let item = self
                .items
                .iter_mut()
                .find(|item| item.id == id)
                .ok_or_else(|| anyhow!("no draft {id} to attach to (HTTP 404)"))?;
            item.attachments.push(attachment.name.clone());
            item.version += 1;
            item.modified = modified;
            Ok(())
        }

        async fn mime(&mut self, id: &str) -> Result<Option<Vec<u8>>> {
            self.check()?;
            if std::mem::take(&mut self.purge_before_mime) {
                self.purge(id);
            }
            Ok(self
                .items
                .iter()
                .find(|item| item.id == id)
                .map(|item| item.raw.clone()))
        }

        /// An item answers from whatever folder it sits in, Purges included.
        async fn version(&mut self, id: &str) -> Result<Option<GraphDraftVersion>> {
            self.check()?;
            if let Some(raw) = self.edit_before_read.take() {
                self.edit(id, &raw);
            }
            if std::mem::take(&mut self.purge_before_read) {
                self.purge(id);
            }
            Ok(self
                .items
                .iter()
                .find(|item| item.id == id)
                .map(|item| GraphDraftVersion {
                    change_key: format!("ck{}", item.version),
                    parent_folder_id: Some(item.folder.clone()),
                }))
        }

        async fn drafts_folder_id(&mut self) -> Result<String> {
            self.check()?;
            Ok(DRAFTS_ID.to_string())
        }

        /// `permanentDelete` with `If-Match`: a draft that holds another
        /// version answers 412 and stays.
        async fn remove(&mut self, id: &str, change_key: &str) -> Result<DraftRemoval> {
            self.check()?;
            if std::mem::take(&mut self.fail_next_remove) {
                self.log.push(format!("remove {id} failed"));
                return Err(anyhow!("Removing a Graph draft failed (HTTP 503)"));
            }
            if let Some(raw) = self.edit_before_remove.take() {
                self.edit(id, &raw);
            }
            if self.removed_elsewhere {
                self.purge(id);
            }
            let Some(item) = self.items.iter().find(|item| item.id == id) else {
                self.log.push(format!("remove {id}"));
                return Ok(DraftRemoval::Gone);
            };
            if item.folder == PURGES_ID {
                self.log.push(format!("remove {id}"));
                return crate::graph::drafts::removal(
                    reqwest::StatusCode::FORBIDDEN,
                    CANNOT_DELETE,
                );
            }
            if format!("ck{}", item.version) != change_key {
                self.log.push(format!("remove {id} refused"));
                return Ok(DraftRemoval::OtherVersion);
            }
            self.log.push(format!("remove {id}"));
            self.purge(id);
            if std::mem::take(&mut self.lose_next_remove_answer) {
                return Err(anyhow!("Removing a Graph draft: the connection dropped"));
            }
            Ok(DraftRemoval::Removed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeGraph;
    use super::*;

    fn block_on<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(future)
    }

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        (dir, store)
    }

    fn message(mid: &str, subject: &str, body: &str) -> Vec<u8> {
        format!(
            "Message-ID: {mid}\r\nSubject: {subject}\r\nTo: Robin <robin@example.com>, \
             kim@example.com\r\nCc: chef@example.com\r\nIn-Reply-To: <parent@example.com>\r\n\
             MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
        )
        .into_bytes()
    }

    /// A listing stands for the linking headers of each draft, a subject
    /// outside ASCII included, under keys that follow the drafts' order of
    /// modification; an edit in place is a new, higher key and the old one
    /// is gone from the folder.
    #[test]
    fn a_listing_keys_each_version_and_carries_the_linking_headers() {
        let (_dir, store) = store();
        let mut graph = FakeGraph::default();
        let first = graph.put(&message("<a@x>", "=?UTF-8?B?w4RuZGVydW5n?=", "eins"));
        graph.put(&message("<b@x>", "Angebot", "zwei"));
        let mut folder = GraphDraftsFolder::new(&store, "evoqs", graph);
        block_on(folder.select("drafts")).unwrap();
        let heads = block_on(folder.heads()).unwrap();
        assert_eq!(heads.len(), 2);
        assert!(heads[0].uid < heads[1].uid);
        let header = &heads[0].header;
        assert_eq!(header_value(header, "Message-ID").as_deref(), Some("<a@x>"));
        assert_eq!(header_value(header, "Subject").as_deref(), Some("Änderung"));
        assert_eq!(
            header_value(header, "To").as_deref(),
            Some("robin@example.com, kim@example.com")
        );
        assert_eq!(
            header_value(header, "Cc").as_deref(),
            Some("chef@example.com")
        );
        assert_eq!(
            header_value(header, "In-Reply-To").as_deref(),
            Some("<parent@example.com>")
        );
        let old = heads[0].uid;

        folder
            .api()
            .edit(&first, &message("<a@x>", "Änderung", "eins, bearbeitet"));
        let again = block_on(folder.heads()).unwrap();
        let edited = again
            .iter()
            .find(|h| header_value(&h.header, "Message-ID").as_deref() == Some("<a@x>"))
            .unwrap()
            .uid;
        assert!(edited > heads[1].uid, "an edit is the newest key");
        assert_eq!(block_on(folder.fetch(old)).unwrap(), None);
        assert!(
            String::from_utf8_lossy(&block_on(folder.fetch(edited)).unwrap().unwrap())
                .contains("bearbeitet")
        );
        assert_eq!(block_on(folder.uids_of("<a@x>")).unwrap(), vec![edited]);
    }

    /// A created copy is keyed and found under its `Message-ID`; a copy
    /// Graph gave a `Message-ID` of its own is removed and the push fails.
    #[test]
    fn a_created_copy_keeps_its_message_id_or_is_removed() {
        let (_dir, store) = store();
        let mut folder = GraphDraftsFolder::new(&store, "evoqs", FakeGraph::default());
        block_on(folder.select("drafts")).unwrap();
        let key = block_on(folder.append(&message("<mp-draft.1@evoqs.de>", "A", "x")))
            .unwrap()
            .expect("a key");
        assert_eq!(
            block_on(folder.uids_of("mp-draft.1@evoqs.de")).unwrap(),
            vec![key]
        );

        folder.api().rewrites_message_id = true;
        let error =
            block_on(folder.append(&message("<mp-draft.2@evoqs.de>", "B", "y"))).unwrap_err();
        assert!(
            error.to_string().contains("could not find it again"),
            "{error}"
        );
        assert_eq!(folder.api().drafts().len(), 1, "the stray copy went");
    }

    /// A claim answers the copies this session removed. One an edit
    /// superseded is not claimed and is named as edited; one another session
    /// removed first is neither. A delete of a superseded version leaves the
    /// edit alone.
    #[test]
    fn a_claim_is_a_removal_this_session_made() {
        let (_dir, store) = store();
        let mut graph = FakeGraph::default();
        let id = graph.put(&message("<a@x>", "A", "x"));
        graph.put(&message("<b@x>", "B", "y"));
        let mut folder = GraphDraftsFolder::new(&store, "evoqs", graph);
        block_on(folder.select("drafts")).unwrap();
        let a = block_on(folder.uids_of("<a@x>")).unwrap();
        let b = block_on(folder.uids_of("<b@x>")).unwrap();

        folder.api().edit(&id, &message("<a@x>", "A", "edited"));
        assert_eq!(block_on(folder.uids_of("<a@x>")).unwrap().len(), 1);
        assert_eq!(
            block_on(folder.claim(&a)).unwrap(),
            Claim {
                removed: Vec::new(),
                edited: a.clone(),
            }
        );
        block_on(folder.delete(&a)).unwrap();
        assert_eq!(folder.api().drafts().len(), 2, "the edit stays");

        folder.api().removed_elsewhere = true;
        assert_eq!(block_on(folder.claim(&b)).unwrap(), Claim::default());
        folder.api().removed_elsewhere = false;
        let a2 = block_on(folder.uids_of("<a@x>")).unwrap();
        assert_eq!(block_on(folder.claim(&a2)).unwrap().removed, a2);
        assert!(folder.api().drafts().is_empty());
    }

    /// A delete removes exactly the version it names: an edit saved just
    /// before the removal answers 412 and stays, and one saved before the
    /// change-key read is never asked to go.
    #[test]
    fn a_delete_removes_only_the_version_it_names() {
        let (_dir, store) = store();
        let mut graph = FakeGraph::default();
        let id = graph.put(&message("<a@x>", "A", "x"));
        let mut folder = GraphDraftsFolder::new(&store, "evoqs", graph);
        block_on(folder.select("drafts")).unwrap();
        let keys = block_on(folder.uids_of("<a@x>")).unwrap();

        folder.api().edit_before_remove = Some(message("<a@x>", "A", "saved late"));
        block_on(folder.delete(&keys)).unwrap();
        assert_eq!(folder.api().log, vec![format!("remove {id} refused")]);
        assert_eq!(folder.api().drafts().len(), 1);

        let keys = block_on(folder.uids_of("<a@x>")).unwrap();
        folder.api().edit_before_read = Some(message("<a@x>", "A", "saved earlier"));
        block_on(folder.delete(&keys)).unwrap();
        assert_eq!(folder.api().log.len(), 1, "no removal asked");
        assert!(String::from_utf8_lossy(&folder.api().drafts()[0].raw).contains("saved earlier"));

        let keys = block_on(folder.uids_of("<a@x>")).unwrap();
        block_on(folder.delete(&keys)).unwrap();
        assert!(folder.api().drafts().is_empty());
    }

    /// A copy another session removed for good, or Outlook moved to Deleted
    /// Items, still answers under its id with a new `changeKey` (PERSO-378):
    /// its removal is gone, not an edit, it is neither claimed nor named as
    /// edited, no `permanentDelete` is sent, and it fetches as gone.
    #[test]
    fn a_copy_that_left_drafts_is_gone_though_its_id_still_answers() {
        let (_dir, store) = store();
        let mut graph = FakeGraph::default();
        let a = graph.put(&message("<a@x>", "A", "x"));
        let b = graph.put(&message("<b@x>", "B", "y"));
        let mut folder = GraphDraftsFolder::new(&store, "evoqs", graph);
        block_on(folder.select("drafts")).unwrap();
        let ka = block_on(folder.uids_of("<a@x>")).unwrap();
        let kb = block_on(folder.uids_of("<b@x>")).unwrap();
        folder.api().purge(&a);
        folder.api().drop_item(&b);

        assert_eq!(block_on(folder.fetch(ka[0])).unwrap(), None);
        for key in [ka[0], kb[0]] {
            assert_eq!(
                block_on(folder.remove_exact(key)).unwrap(),
                DraftRemoval::Gone
            );
        }
        assert_eq!(block_on(folder.claim(&ka)).unwrap(), Claim::default());
        assert!(folder.api().log.is_empty(), "{:?}", folder.api().log);
    }

    /// A draft a Graph staged send created, under the outbox row's
    /// `Message-ID`, is not listed, so the reconcile never imports it.
    #[test]
    fn a_staged_send_draft_is_not_listed() {
        let (dir, store) = store();
        let blobs = crate::store::BlobStore::new(dir.path().join("blobs"));
        crate::outbox::enqueue(
            &store,
            &blobs,
            "evoqs",
            None,
            "<send.1@evoqs.de>",
            b"Message-ID: <send.1@evoqs.de>\r\n\r\nx",
            &crate::outbox::Envelope::default(),
        )
        .unwrap();
        let mut graph = FakeGraph::default();
        graph.put(&message("<send.1@evoqs.de>", "Big", "x"));
        graph.put(&message("<outlook.1@evoqs.de>", "Mine", "y"));
        let mut folder = GraphDraftsFolder::new(&store, "evoqs", graph);
        block_on(folder.select("drafts")).unwrap();
        let heads = block_on(folder.heads()).unwrap();
        assert_eq!(heads.len(), 1);
        assert_eq!(
            header_value(&heads[0].header, "Message-ID").as_deref(),
            Some("<outlook.1@evoqs.de>")
        );
    }

    /// A note's message, which passes through Drafts on its way to the
    /// notes folder (PERSO-373), is not listed, so the reconcile never
    /// imports it as a draft.
    #[test]
    fn a_note_on_its_way_to_the_notes_folder_is_not_listed() {
        let (_dir, store) = store();
        let mut graph = FakeGraph::default();
        graph.put(&message(
            "<mp-note.c1a2b3c4.1763287500.n.0011223344556677@evoqs.de>",
            "Note: Budget",
            "x",
        ));
        graph.put(&message("<outlook.1@evoqs.de>", "Mine", "y"));
        let mut folder = GraphDraftsFolder::new(&store, "evoqs", graph);
        block_on(folder.select("drafts")).unwrap();
        let heads = block_on(folder.heads()).unwrap();
        assert_eq!(heads.len(), 1);
        assert_eq!(
            header_value(&heads[0].header, "Message-ID").as_deref(),
            Some("<outlook.1@evoqs.de>")
        );
    }

    /// The live requests sign in through the login gate: with a refusal held
    /// for the account, every call fails at once with that refusal, and no
    /// token is asked for.
    #[test]
    fn the_live_requests_go_through_the_login_gate() {
        let _data = crate::config::test_env::TestDataDir::new();
        let account = "gated-drafts";
        let login = crate::login_gate::Login::Graph(account.to_string());
        let rejected = crate::login_gate::LoginRejected::new(
            mp_protocol::account::RejectedLogin::Graph,
            "invalid_grant".to_string(),
        );
        crate::login_gate::record(&login, "", &rejected);
        let mut live = LiveGraphDrafts::new(GraphConfig {
            client_id: "client".to_string(),
            tenant_id: "tenant".to_string(),
            username: "me@evoqs.de".to_string(),
            account_name: account.to_string(),
            scopes: String::new(),
        });
        let error = block_on(live.list(crate::graph::drafts::DRAFTS_FOLDER)).unwrap_err();
        assert!(
            crate::login_gate::login_rejected(&error).is_some(),
            "{error:#}"
        );
        assert!(live.client.is_none());
        crate::login_gate::forget(&login);
    }
}
