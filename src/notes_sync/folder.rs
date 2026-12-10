//! An account's notes folder as the notes sync sees it: five operations
//! behind a trait, so the pass runs offline against a fake and against IMAP
//! or Graph in the daemon (PERSO-373).

use std::future::Future;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use log::warn;

use crate::config::{GraphConfig, ImapConfig};
use crate::daemon::notes::{self, LeftInDrafts};
use crate::draft_mirror::folder::header_value;
use crate::graph::drafts::{DraftRemoval, GraphDraftVersion};
use crate::imap_client::checked::Checked;
use crate::imap_client::words::keeping_silence;
use crate::imap_client::PooledSession;

/// One message of the folder: how the folder names it, and its
/// `Message-ID`, which is what the pass reads a version's stamp from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The IMAP UID, or the Graph message id.
    pub handle: String,
    pub message_id: String,
}

/// The notes folder of one account. [`NotesFolder::open`] comes first, and
/// creates the folder when the server has none.
pub trait NotesFolder {
    fn open(&mut self) -> impl Future<Output = Result<()>>;

    /// Every message of the folder, `\Deleted` ones left out.
    fn entries(&mut self) -> impl Future<Output = Result<Vec<Entry>>>;

    /// One message whole, `None` when it is gone.
    fn fetch(&mut self, handle: &str) -> impl Future<Output = Result<Option<Vec<u8>>>>;

    fn append(&mut self, raw: &[u8]) -> impl Future<Output = Result<()>>;

    /// Remove the messages `handles` names.
    fn delete(&mut self, handles: &[String]) -> impl Future<Output = Result<()>>;
}

/// The folder over a session borrowed from the account's IMAP pool, which a
/// failed command poisons, as in [`crate::draft_mirror::folder`].
pub struct ImapNotesFolder {
    config: ImapConfig,
    session: Option<PooledSession>,
    mailbox: Option<String>,
    uidplus: bool,
    /// The UIDVALIDITY [`NotesFolder::open`] read, which numbers the
    /// handles the pass holds.
    uidvalidity: u32,
}

impl ImapNotesFolder {
    pub fn new(config: ImapConfig) -> ImapNotesFolder {
        ImapNotesFolder {
            config,
            session: None,
            mailbox: None,
            uidplus: false,
            uidvalidity: 0,
        }
    }

    /// The session, checked out of the pool when the last one failed, and
    /// then with the notes folder selected again once it was opened: a
    /// pooled session may have another mailbox selected, where a STORE or
    /// an EXPUNGE by UID would land.
    ///
    /// The folder selected again must carry the UIDVALIDITY
    /// [`NotesFolder::open`] read: the pass still holds handles of that
    /// numbering, which under another would name other versions. Under
    /// another the command fails and the session is not kept, so every
    /// later command of the pass fails too and the next pass opens the
    /// folder anew (PERSO-418).
    async fn pooled(&mut self) -> Result<&mut PooledSession> {
        if self.session.is_none() {
            let mut session = crate::imap_client::checkout(&self.config).await?;
            if let Some(mailbox) = &self.mailbox {
                let selected = session.command().select(mailbox).await;
                let uidvalidity = match session.check(selected) {
                    Ok(selected) => selected.uid_validity.unwrap_or_default(),
                    Err(e) => {
                        return Err(crate::imap_client::words::keeping_silence(
                            &e,
                            anyhow!(
                                "Failed to select {mailbox}: {}",
                                crate::imap_client::words::server_words(&e)
                            ),
                        ))
                    }
                };
                if uidvalidity != self.uidvalidity {
                    return Err(anyhow!(
                        "{mailbox} came back under UIDVALIDITY {uidvalidity} \
                         in place of {}: its UIDs name other messages now",
                        self.uidvalidity
                    ));
                }
            }
            self.session = Some(session);
        }
        Ok(self.session.as_mut().expect("checked out just now"))
    }

    /// The session, checked out of the pool when the last one failed, with
    /// no folder selected again: what [`NotesFolder::open`] runs on, which
    /// selects the folder itself and reads its UIDVALIDITY anew.
    async fn unselected(&mut self) -> Result<&mut PooledSession> {
        if self.session.is_none() {
            self.session = Some(crate::imap_client::checkout(&self.config).await?);
        }
        Ok(self.session.as_mut().expect("checked out just now"))
    }

    fn mailbox(&self) -> Result<String> {
        self.mailbox
            .clone()
            .ok_or_else(|| anyhow!("the notes folder was used before it was opened"))
    }

    /// Settle one command, poisoning and dropping the session when it
    /// failed. A command left unsettled, its future dropped mid-answer,
    /// keeps the session from going back to the pool (PERSO-415).
    fn settle<T>(&mut self, result: Result<T>) -> Result<T> {
        let result = match self.session.as_mut() {
            Some(session) => session.check(result),
            None => result,
        };
        if result.is_err() {
            self.session = None;
        }
        result
    }
}

/// The name the server knows the notes folder by: the one a `LIST` of
/// `*<FOLDER>` gives, at any depth; else `Folders/<FOLDER>` on Proton
/// Bridge, which keeps a user's folders under `Folders` and refuses one at
/// the top level, and `<FOLDER>` elsewhere. The answer says whether it
/// still has to be created.
async fn locate<T>(session: &mut async_imap::Session<T>) -> Result<(String, bool)>
where
    T: futures::io::AsyncRead + futures::io::AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let words = |e: &async_imap::error::Error| crate::imap_client::words::server_words(e);
    let found = session
        .list_checked("", &format!("*{}", super::FOLDER))
        .await
        .map_err(|e| {
            crate::imap_client::words::keeping_silence(
                &e,
                anyhow!("Failed to list the notes folder: {}", words(&e)),
            )
        })?;
    let named = found
        .into_iter()
        .find(|listed| super::is_notes_folder(&listed.name, listed.delimiter.as_deref()));
    if let Some(listed) = named {
        return Ok((listed.name, false));
    }
    let top = session.list_checked("", "%").await.map_err(|e| {
        crate::imap_client::words::keeping_silence(
            &e,
            anyhow!("Failed to list the top-level folders: {}", words(&e)),
        )
    })?;
    let parent = |name: &str| {
        top.iter().find(|listed| {
            listed.name.eq_ignore_ascii_case(name)
                && !listed
                    .delimiter
                    .as_deref()
                    .is_some_and(|d| !d.is_empty() && listed.name.contains(d))
        })
    };
    match (parent("Folders"), parent("Labels")) {
        (Some(folders), Some(_)) => {
            let delimiter = folders.delimiter.as_deref().unwrap_or("/");
            Ok((
                format!("{}{delimiter}{}", folders.name, super::FOLDER),
                true,
            ))
        }
        _ => Ok((super::FOLDER.to_string(), true)),
    }
}

impl NotesFolder for ImapNotesFolder {
    async fn open(&mut self) -> Result<()> {
        let result = async {
            let pooled = self.unselected().await?;
            let uidplus = pooled.caps().uidplus;
            let session = pooled.command();
            let words = |e: &async_imap::error::Error| crate::imap_client::words::server_words(e);
            let (mailbox, missing) = locate(session).await?;
            // The other machine may create the folder between the LIST and
            // the CREATE: a refused CREATE falls back on selecting it, and
            // the CREATE's words are the error only when that fails too.
            let refused = match missing {
                true => session.create_checked(&mailbox).await.err().map(|e| {
                    keeping_silence(&e, anyhow!("Failed to create {mailbox}: {}", words(&e)))
                }),
                false => None,
            };
            let selected = session.select(&mailbox).await.map_err(|e| {
                refused.unwrap_or_else(|| {
                    keeping_silence(&e, anyhow!("Failed to select {mailbox}: {}", words(&e)))
                })
            })?;
            Ok((mailbox, uidplus, selected.uid_validity.unwrap_or_default()))
        }
        .await;
        let (mailbox, uidplus, uidvalidity) = self.settle(result)?;
        self.mailbox = Some(mailbox);
        self.uidplus = uidplus;
        self.uidvalidity = uidvalidity;
        Ok(())
    }

    async fn entries(&mut self) -> Result<Vec<Entry>> {
        let result = async {
            let session = self.pooled().await?.command();
            let words = |e: &async_imap::error::Error| crate::imap_client::words::server_words(e);
            let undeleted = session.uid_search_checked("UNDELETED").await.map_err(|e| {
                crate::imap_client::words::keeping_silence(
                    &e,
                    anyhow!("UID SEARCH in the notes folder failed: {}", words(&e)),
                )
            })?;
            if undeleted.is_empty() {
                return Ok(Vec::new());
            }
            let mut uids: Vec<u32> = undeleted.into_iter().collect();
            uids.sort_unstable();
            let set = uids
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let fetched = session
                .uid_fetch_checked(&set, "(UID BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)])")
                .await
                .map_err(|e| {
                    crate::imap_client::words::keeping_silence(
                        &e,
                        anyhow!("Failed to fetch the notes' headers: {}", words(&e)),
                    )
                })?;
            let mut entries: Vec<(u32, Entry)> = fetched
                .iter()
                .filter_map(|msg| {
                    let uid = msg.uid?;
                    Some((
                        uid,
                        Entry {
                            handle: uid.to_string(),
                            message_id: header_value(msg.header()?, "Message-ID")?,
                        },
                    ))
                })
                .collect();
            entries.sort_by_key(|(uid, _)| *uid);
            Ok(entries.into_iter().map(|(_, entry)| entry).collect())
        }
        .await;
        self.settle(result)
    }

    async fn fetch(&mut self, handle: &str) -> Result<Option<Vec<u8>>> {
        let uid: u32 = handle
            .parse()
            .map_err(|_| anyhow!("{handle} is no IMAP UID"))?;
        let result = async {
            let fetched = self
                .pooled()
                .await?
                .command()
                .uid_fetch_checked(&uid.to_string(), "(UID BODY.PEEK[])")
                .await
                .map_err(|e| {
                    crate::imap_client::words::keeping_silence(
                        &e,
                        anyhow!(
                            "Failed to fetch note message {uid}: {}",
                            crate::imap_client::words::server_words(&e)
                        ),
                    )
                })?;
            Ok(fetched
                .iter()
                .find(|msg| msg.uid == Some(uid))
                .and_then(|msg| msg.body())
                .map(<[u8]>::to_vec))
        }
        .await;
        self.settle(result)
    }

    async fn append(&mut self, raw: &[u8]) -> Result<()> {
        let mailbox = self.mailbox()?;
        let result = async {
            let session = self.pooled().await?.command();
            crate::imap_client::append_with_uid(session, &mailbox, "(\\Seen)", raw)
                .await
                .map_err(|e| {
                    crate::imap_client::words::reworded(
                        &e,
                        format!("Failed to APPEND to '{mailbox}': {e}"),
                    )
                })
        }
        .await;
        self.settle(result).map(|_| ())
    }

    async fn delete(&mut self, handles: &[String]) -> Result<()> {
        if handles.is_empty() {
            return Ok(());
        }
        let set = handles.join(",");
        let uidplus = self.uidplus;
        let result = async {
            let session = self.pooled().await?.command();
            let words = |e: &async_imap::error::Error| crate::imap_client::words::server_words(e);
            session
                .uid_store_checked(&set, "+FLAGS (\\Deleted)")
                .await
                .map_err(|e| {
                    crate::imap_client::words::keeping_silence(
                        &e,
                        anyhow!("Failed to flag {set} deleted: {}", words(&e)),
                    )
                })?;
            if uidplus {
                session.uid_expunge_checked(&set).await.map_err(|e| {
                    crate::imap_client::words::keeping_silence(
                        &e,
                        anyhow!("Failed to expunge {set}: {}", words(&e)),
                    )
                })?;
            }
            Ok(())
        }
        .await;
        self.settle(result)
    }
}

/// The Graph requests the notes folder makes, behind a trait so the folder
/// runs offline against a fake.
pub trait GraphNotesApi {
    /// The id of the top-level folder `name`, hidden or not.
    fn find_folder(&mut self, name: &str) -> impl Future<Output = Result<Option<String>>>;

    /// Create the top-level folder `name`, hidden, and answer with its id.
    fn create_folder(&mut self, name: &str) -> impl Future<Output = Result<String>>;

    /// Every message of `folder` as `(id, Message-ID)`.
    fn list(&mut self, folder: &str) -> impl Future<Output = Result<Vec<(String, String)>>>;

    /// The messages in Drafts under `message_id`, each as its id and its
    /// `changeKey`.
    fn in_drafts(&mut self, message_id: &str) -> impl Future<Output = Result<Vec<LeftInDrafts>>>;

    /// Create a message from MIME, in Drafts, and answer with its id and its
    /// `changeKey`.
    fn create(&mut self, raw: &[u8]) -> impl Future<Output = Result<LeftInDrafts>>;

    /// Move the message `id` into `folder`.
    fn move_into(&mut self, id: &str, folder: &str) -> impl Future<Output = Result<()>>;

    /// The MIME of the message `id`, `None` when it is gone.
    fn mime(&mut self, id: &str) -> impl Future<Output = Result<Option<Vec<u8>>>>;

    /// The version the message `id` holds and the folder it sits in, `None`
    /// when no message has the id.
    fn version(&mut self, id: &str) -> impl Future<Output = Result<Option<GraphDraftVersion>>>;

    /// Remove the message `id` for good; one already gone is no error.
    fn remove(&mut self, id: &str) -> impl Future<Output = Result<()>>;

    /// Remove the message `version.id` for good only while it holds the
    /// version `version.change_key`; one edited since stays.
    fn remove_version(
        &mut self,
        version: &LeftInDrafts,
    ) -> impl Future<Output = Result<DraftRemoval>>;
}

/// The requests over the account's Graph client, signed in on first use
/// through the login gate, as [`crate::draft_mirror::graph_folder::LiveGraphDrafts`].
pub struct LiveGraphNotes {
    config: GraphConfig,
    client: Option<crate::graph::GraphClient>,
}

impl LiveGraphNotes {
    pub fn new(config: GraphConfig) -> LiveGraphNotes {
        LiveGraphNotes {
            config,
            client: None,
        }
    }

    async fn client(&mut self) -> Result<&crate::graph::GraphClient> {
        if self.client.is_none() {
            self.client = Some(crate::graph::GraphClient::new_async(&self.config).await?);
        }
        Ok(self.client.as_ref().expect("signed in just now"))
    }
}

impl GraphNotesApi for LiveGraphNotes {
    async fn find_folder(&mut self, name: &str) -> Result<Option<String>> {
        self.client().await?.find_notes_folder(name).await
    }

    async fn create_folder(&mut self, name: &str) -> Result<String> {
        self.client().await?.create_notes_folder(name).await
    }

    async fn list(&mut self, folder: &str) -> Result<Vec<(String, String)>> {
        self.client().await?.notes_folder_messages(folder).await
    }

    async fn in_drafts(&mut self, message_id: &str) -> Result<Vec<LeftInDrafts>> {
        let client = self.client().await?;
        let drafts = crate::graph::drafts::DRAFTS_FOLDER;
        let heads = client.find_drafts(drafts, message_id).await?;
        Ok(heads.into_iter().map(left).collect())
    }

    async fn create(&mut self, raw: &[u8]) -> Result<LeftInDrafts> {
        Ok(left(self.client().await?.create_draft_copy(raw).await?))
    }

    async fn move_into(&mut self, id: &str, folder: &str) -> Result<()> {
        self.client().await?.move_into(id, folder).await.map(|_| ())
    }

    async fn mime(&mut self, id: &str) -> Result<Option<Vec<u8>>> {
        self.client().await?.draft_mime(id).await
    }

    async fn version(&mut self, id: &str) -> Result<Option<GraphDraftVersion>> {
        self.client().await?.draft_version(id).await
    }

    async fn remove(&mut self, id: &str) -> Result<()> {
        self.client().await?.remove_draft(id).await.map(|_| ())
    }

    async fn remove_version(&mut self, version: &LeftInDrafts) -> Result<DraftRemoval> {
        let client = self.client().await?;
        client
            .remove_draft_version(&version.id, &version.change_key)
            .await
    }
}

fn left(head: crate::graph::drafts::GraphDraftHead) -> LeftInDrafts {
    LeftInDrafts {
        id: head.id,
        change_key: head.change_key,
    }
}

/// The notes folder of a Graph account, hidden from Outlook from its
/// creation. Graph creates a message from MIME only in Drafts, so a note's
/// message is created there and moved in at once; the drafts mirror leaves
/// it alone meanwhile ([`crate::draft_mirror::graph_folder`]). A message
/// left in Drafts is recorded in this machine's notes file, at `notes`.
pub struct GraphNotesFolder<A> {
    pub api: A,
    notes: PathBuf,
    folder: Option<String>,
}

impl<A: GraphNotesApi> GraphNotesFolder<A> {
    pub fn new(api: A, notes: &Path) -> GraphNotesFolder<A> {
        GraphNotesFolder {
            api,
            notes: notes.to_path_buf(),
            folder: None,
        }
    }

    fn folder(&self) -> Result<String> {
        self.folder
            .clone()
            .ok_or_else(|| anyhow!("the notes folder was used before it was opened"))
    }
}

impl<A: GraphNotesApi> GraphNotesFolder<A> {
    /// Move `created` into `folder`, answering how that went and whether
    /// the message stays behind in Drafts.
    async fn settle_move(
        &mut self,
        created: &LeftInDrafts,
        message_id: &str,
        folder: &str,
    ) -> (Result<()>, bool) {
        let id = &created.id;
        let Err(e) = self.api.move_into(id, folder).await else {
            return (Ok(()), false);
        };
        let in_drafts = match self.api.in_drafts(message_id).await {
            Ok(in_drafts) => in_drafts,
            Err(read) => return (Err(read), true),
        };
        if in_drafts.contains(created) {
            return match self.api.remove_version(created).await {
                Ok(DraftRemoval::OtherVersion) => {
                    warn!("[notes] a note's message {id} was edited in Drafts and stays there");
                    (Err(e), false)
                }
                Ok(_) => (Err(e), false),
                Err(removal) => {
                    warn!("[notes] a note's message {id} stays in Drafts: {removal:#}");
                    (Err(e), true)
                }
            };
        }
        if in_drafts.iter().any(|left| left.id == *id) {
            warn!("[notes] a note's message {id} was edited in Drafts and stays there");
            return (Err(e), false);
        }
        match self.api.list(folder).await {
            Ok(landed) if landed.iter().any(|(_, mid)| mid == message_id) => (Ok(()), false),
            Ok(_) => (Err(e), false),
            Err(read) => (Err(read), false),
        }
    }
}

impl<A: GraphNotesApi> NotesFolder for GraphNotesFolder<A> {
    async fn open(&mut self) -> Result<()> {
        let id = match self.api.find_folder(super::FOLDER).await? {
            Some(id) => id,
            None => self.api.create_folder(super::FOLDER).await?,
        };
        self.folder = Some(id);
        Ok(())
    }

    async fn entries(&mut self) -> Result<Vec<Entry>> {
        let folder = self.folder()?;
        Ok(self
            .api
            .list(&folder)
            .await?
            .into_iter()
            .map(|(handle, message_id)| Entry { handle, message_id })
            .collect())
    }

    /// A message's MIME, `None` when it is gone or no longer in the notes
    /// folder: one removed for good since the listing keeps answering by its
    /// id, from Recoverable Items/Purges, so its folder is read after its
    /// MIME (PERSO-422).
    async fn fetch(&mut self, handle: &str) -> Result<Option<Vec<u8>>> {
        let folder = self.folder()?;
        let Some(raw) = self.api.mime(handle).await? else {
            return Ok(None);
        };
        let here = self
            .api
            .version(handle)
            .await?
            .is_some_and(|version| version.live_in(&folder).is_some());
        Ok(here.then_some(raw))
    }

    /// The message an earlier append left in Drafts is moved instead of
    /// created again, while its `changeKey` is still the one it had then:
    /// one changed in Drafts in any way since is the user's and stays there.
    /// After a failed move, a message still in Drafts is removed again while
    /// it holds the `changeKey` it was created with, so no note lingers
    /// there, and recorded when that fails too; one edited during the move
    /// is the user's and stays, and one the notes folder holds is kept: the
    /// move went through and only its answer was lost.
    async fn append(&mut self, raw: &[u8]) -> Result<()> {
        let folder = self.folder()?;
        let message_id = header_value(raw, "Message-ID")
            .ok_or_else(|| anyhow!("a note's message carries no Message-ID"))?;
        let recorded = notes::left_in_drafts(&self.notes, &message_id)?;
        let mut left = None;
        if let Some(recorded) = recorded {
            if self.api.in_drafts(&message_id).await?.contains(&recorded) {
                left = Some(recorded);
            }
        }
        let created = match left {
            Some(left) => left,
            None => self.api.create(raw).await?,
        };
        let (moved, stays) = self.settle_move(&created, &message_id, &folder).await;
        notes::leave_in_drafts(&self.notes, &message_id, stays.then_some(created))?;
        moved
    }

    async fn delete(&mut self, handles: &[String]) -> Result<()> {
        for handle in handles {
            self.api.remove(handle).await?;
        }
        Ok(())
    }
}

/// A folder in memory, for the pass's tests.
#[cfg(test)]
pub mod fake {
    use super::*;

    #[derive(Default)]
    pub struct FakeNotesFolder {
        /// Each message by its handle, in the order appended.
        pub messages: Vec<(String, Vec<u8>)>,
        next: u32,
        pub opened: bool,
        /// The handles every fetch named.
        pub fetched: Vec<String>,
        /// Handles whose removal is refused: a delete removes the handles
        /// it names one by one, as Graph does, and stops at the first of
        /// these with an error.
        pub refused_deletes: Vec<String>,
    }

    impl FakeNotesFolder {
        pub fn put(&mut self, raw: Vec<u8>) -> String {
            self.next += 1;
            let handle = self.next.to_string();
            self.messages.push((handle.clone(), raw));
            handle
        }

        pub fn message_ids(&self) -> Vec<String> {
            self.messages
                .iter()
                .filter_map(|(_, raw)| header_value(raw, "Message-ID"))
                .collect()
        }
    }

    impl NotesFolder for FakeNotesFolder {
        async fn open(&mut self) -> Result<()> {
            self.opened = true;
            Ok(())
        }

        async fn entries(&mut self) -> Result<Vec<Entry>> {
            Ok(self
                .messages
                .iter()
                .filter_map(|(handle, raw)| {
                    Some(Entry {
                        handle: handle.clone(),
                        message_id: header_value(raw, "Message-ID")?,
                    })
                })
                .collect())
        }

        async fn fetch(&mut self, handle: &str) -> Result<Option<Vec<u8>>> {
            self.fetched.push(handle.to_string());
            Ok(self
                .messages
                .iter()
                .find(|(h, _)| h == handle)
                .map(|(_, raw)| raw.clone()))
        }

        async fn append(&mut self, raw: &[u8]) -> Result<()> {
            assert!(self.opened, "append before open");
            self.put(raw.to_vec());
            Ok(())
        }

        async fn delete(&mut self, handles: &[String]) -> Result<()> {
            for handle in handles {
                if self.refused_deletes.contains(handle) {
                    return Err(anyhow!("removing {handle} was refused"));
                }
                self.messages.retain(|(h, _)| h != handle);
            }
            Ok(())
        }
    }

    /// One folder of the fake Graph mailbox.
    #[derive(Clone, Debug)]
    pub struct GraphFolder {
        pub id: String,
        pub name: String,
        pub hidden: bool,
    }

    /// One message of the fake Graph mailbox.
    #[derive(Clone, Debug)]
    pub struct GraphItem {
        pub id: String,
        /// The id of the folder it sits in, `drafts` for Drafts.
        pub folder: String,
        pub subject: String,
        pub message_id: String,
        pub raw: Vec<u8>,
    }

    /// A Graph mailbox in memory: folders by id, and every message in any
    /// of them.
    #[derive(Debug, Default)]
    pub struct FakeGraphNotes {
        pub folders: Vec<GraphFolder>,
        pub items: Vec<GraphItem>,
        next: u32,
        /// The next move fails, as a 503 does: the message stays in Drafts.
        pub fail_next_move: bool,
        /// Every move fails and leaves the message in Drafts.
        pub fail_moves: bool,
        /// Every move goes through, and its answer is lost as an error.
        pub lose_move_answers: bool,
        /// Every removal is refused.
        pub refuse_removes: bool,
        /// Each failed move gives the message a recipient first, as an edit
        /// someone saves in Drafts while the move is under way.
        pub edit_on_failed_move: bool,
        /// Another session removes for good the message the next MIME read
        /// names, just before the read: it goes to Recoverable Items/Purges,
        /// where its id keeps answering with its MIME (PERSO-422).
        pub purge_before_mime: bool,
    }

    /// Recoverable Items/Purges, where `permanentDelete` leaves a message.
    pub const PURGES_ID: &str = "purges";

    impl GraphItem {
        /// The item as Drafts lists it, its `changeKey` a hash of its MIME,
        /// which every change to the item moves.
        fn left(&self) -> LeftInDrafts {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            self.raw.hash(&mut hasher);
            LeftInDrafts {
                id: self.id.clone(),
                change_key: format!("ck-{:x}", hasher.finish()),
            }
        }
    }

    impl FakeGraphNotes {
        fn id(&mut self) -> String {
            self.next += 1;
            format!("AAMk-{}", self.next)
        }
    }

    impl GraphNotesApi for FakeGraphNotes {
        async fn find_folder(&mut self, name: &str) -> Result<Option<String>> {
            Ok(self
                .folders
                .iter()
                .find(|f| f.name == name)
                .map(|f| f.id.clone()))
        }

        async fn create_folder(&mut self, name: &str) -> Result<String> {
            assert!(
                !self.folders.iter().any(|f| f.name == name),
                "{name} created twice"
            );
            let id = self.id();
            self.folders.push(GraphFolder {
                id: id.clone(),
                name: name.to_string(),
                hidden: true,
            });
            Ok(id)
        }

        async fn list(&mut self, folder: &str) -> Result<Vec<(String, String)>> {
            Ok(self
                .items
                .iter()
                .filter(|item| item.folder == folder)
                .map(|item| (item.id.clone(), item.message_id.clone()))
                .collect())
        }

        async fn in_drafts(&mut self, message_id: &str) -> Result<Vec<LeftInDrafts>> {
            Ok(self
                .items
                .iter()
                .filter(|item| item.folder == "drafts" && item.message_id == message_id)
                .map(GraphItem::left)
                .collect())
        }

        async fn create(&mut self, raw: &[u8]) -> Result<LeftInDrafts> {
            let id = self.id();
            self.items.push(GraphItem {
                id: id.clone(),
                folder: "drafts".to_string(),
                subject: header_value(raw, "Subject").unwrap_or_default(),
                message_id: header_value(raw, "Message-ID").unwrap_or_default(),
                raw: raw.to_vec(),
            });
            Ok(self.items.last().expect("pushed just now").left())
        }

        async fn move_into(&mut self, id: &str, folder: &str) -> Result<()> {
            if std::mem::take(&mut self.fail_next_move) || self.fail_moves {
                if self.edit_on_failed_move {
                    let item = self.items.iter_mut().find(|item| item.id == id);
                    let item = item.ok_or_else(|| anyhow!("no message {id} to move"))?;
                    item.raw = [b"To: recipient@example.org\r\n".as_slice(), &item.raw].concat();
                }
                return Err(anyhow!("Moving a note failed (HTTP 503)"));
            }
            let item = self
                .items
                .iter_mut()
                .find(|item| item.id == id)
                .ok_or_else(|| anyhow!("no message {id} to move"))?;
            item.folder = folder.to_string();
            if self.lose_move_answers {
                return Err(anyhow!("Moving a note: reading the answer failed"));
            }
            Ok(())
        }

        async fn mime(&mut self, id: &str) -> Result<Option<Vec<u8>>> {
            if std::mem::take(&mut self.purge_before_mime) {
                if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
                    item.folder = PURGES_ID.to_string();
                }
            }
            Ok(self
                .items
                .iter()
                .find(|item| item.id == id)
                .map(|item| item.raw.clone()))
        }

        async fn version(&mut self, id: &str) -> Result<Option<GraphDraftVersion>> {
            Ok(self
                .items
                .iter()
                .find(|item| item.id == id)
                .map(|item| GraphDraftVersion {
                    change_key: item.left().change_key,
                    parent_folder_id: Some(item.folder.clone()),
                }))
        }

        async fn remove(&mut self, id: &str) -> Result<()> {
            if self.refuse_removes {
                return Err(anyhow!("Removing a note's message failed (HTTP 503)"));
            }
            self.items.retain(|item| item.id != id);
            Ok(())
        }

        async fn remove_version(&mut self, version: &LeftInDrafts) -> Result<DraftRemoval> {
            if self.refuse_removes {
                return Err(anyhow!("Removing a note's message failed (HTTP 503)"));
            }
            let Some(at) = self.items.iter().position(|item| item.id == version.id) else {
                return Ok(DraftRemoval::Gone);
            };
            if self.items[at].left() != *version {
                return Ok(DraftRemoval::OtherVersion);
            }
            self.items.remove(at);
            Ok(DraftRemoval::Removed)
        }
    }
}
