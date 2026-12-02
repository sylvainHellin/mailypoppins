//! An account's notes folder as the notes sync sees it: five operations
//! behind a trait, so the pass runs offline against a fake and against IMAP
//! in the daemon (PERSO-373).

use std::future::Future;

use anyhow::{anyhow, Result};

use crate::config::ImapConfig;
use crate::draft_mirror::folder::header_value;
use crate::imap_client::checked::Checked;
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
}

impl ImapNotesFolder {
    pub fn new(config: ImapConfig) -> ImapNotesFolder {
        ImapNotesFolder {
            config,
            session: None,
            mailbox: None,
            uidplus: false,
        }
    }

    async fn pooled(&mut self) -> Result<&mut PooledSession> {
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

    fn settle<T>(&mut self, result: Result<T>) -> Result<T> {
        if result.is_err() {
            if let Some(mut session) = self.session.take() {
                session.poison();
            }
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
    let words = |e: async_imap::error::Error| crate::imap_client::words::server_words(&e);
    let found = session
        .list_checked("", &format!("*{}", super::FOLDER))
        .await
        .map_err(|e| anyhow!("Failed to list the notes folder: {}", words(e)))?;
    let named = found
        .into_iter()
        .find(|listed| super::is_notes_folder(&listed.name, listed.delimiter.as_deref()));
    if let Some(listed) = named {
        return Ok((listed.name, false));
    }
    let top = session
        .list_checked("", "%")
        .await
        .map_err(|e| anyhow!("Failed to list the top-level folders: {}", words(e)))?;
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
            let pooled = self.pooled().await?;
            let uidplus = pooled.caps().uidplus;
            let session = pooled.session();
            let (mailbox, missing) = locate(session).await?;
            // Exchange may leave the folder out of LIST once EWS hid it
            // (`super::hide`): a refused CREATE falls back on selecting it.
            if missing {
                if let Err(e) = session.create_checked(&mailbox).await {
                    let refused = anyhow!(
                        "Failed to create {mailbox}: {}",
                        crate::imap_client::words::server_words(&e)
                    );
                    session.select(&mailbox).await.map_err(|_| refused)?;
                    return Ok((mailbox, uidplus));
                }
            }
            session.select(&mailbox).await.map_err(|e| {
                anyhow!(
                    "Failed to select {mailbox}: {}",
                    crate::imap_client::words::server_words(&e)
                )
            })?;
            Ok((mailbox, uidplus))
        }
        .await;
        let (mailbox, uidplus) = self.settle(result)?;
        self.mailbox = Some(mailbox);
        self.uidplus = uidplus;
        Ok(())
    }

    async fn entries(&mut self) -> Result<Vec<Entry>> {
        let result = async {
            let session = self.pooled().await?.session();
            let words = |e: async_imap::error::Error| crate::imap_client::words::server_words(&e);
            let undeleted = session
                .uid_search_checked("UNDELETED")
                .await
                .map_err(|e| anyhow!("UID SEARCH in the notes folder failed: {}", words(e)))?;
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
                .map_err(|e| anyhow!("Failed to fetch the notes' headers: {}", words(e)))?;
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
                .session()
                .uid_fetch_checked(&uid.to_string(), "(UID BODY.PEEK[])")
                .await
                .map_err(|e| {
                    anyhow!(
                        "Failed to fetch note message {uid}: {}",
                        crate::imap_client::words::server_words(&e)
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
            let session = self.pooled().await?.session();
            crate::imap_client::append_with_uid(session, &mailbox, "(\\Seen)", raw)
                .await
                .map_err(|e| anyhow!("Failed to APPEND to '{mailbox}': {e}"))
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
            let session = self.pooled().await?.session();
            let words = |e: async_imap::error::Error| crate::imap_client::words::server_words(&e);
            session
                .uid_store_checked(&set, "+FLAGS (\\Deleted)")
                .await
                .map_err(|e| anyhow!("Failed to flag {set} deleted: {}", words(e)))?;
            if uidplus {
                session
                    .uid_expunge_checked(&set)
                    .await
                    .map_err(|e| anyhow!("Failed to expunge {set}: {}", words(e)))?;
            }
            Ok(())
        }
        .await;
        self.settle(result)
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
            self.messages.retain(|(h, _)| !handles.contains(h));
            Ok(())
        }
    }
}
