//! The server Drafts folder as the mirror sees it: six operations behind a
//! trait, so the push, the delete and the reconcile run offline against a fake
//! and against IMAP in the daemon (#0143).

use std::collections::HashMap;
use std::fmt;
use std::future::Future;

use anyhow::{anyhow, Result};
use futures::io::{AsyncRead, AsyncWrite};

use crate::imap_client::checked::Checked;

use crate::config::ImapConfig;
use crate::imap_client::PooledSession;

/// What a [`DraftsFolder::claim`] did with the copies it was given.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Claim {
    /// The copies this session removed.
    pub removed: Vec<u32>,
    /// The copies left in place because they hold another version than the
    /// one the claim named: an edit saved in place since they were found
    /// (Graph, PERSO-182). Always empty on IMAP, where a message never
    /// changes.
    pub edited: Vec<u32>,
}

/// What a `SELECT` of the folder says about it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FolderInfo {
    /// The folder's UIDVALIDITY, without which a UID means nothing.
    pub uidvalidity: u32,
    /// Whether the server offers `UIDPLUS`, which is what lets a delete
    /// expunge one UID; without it a copy is only flagged `\Deleted`, since a
    /// plain `EXPUNGE` would also take what another client flagged.
    pub uidplus: bool,
}

/// One message of the folder, by its header: what the reconcile reads to
/// link copies to files before it downloads any body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerHead {
    pub uid: u32,
    /// The [`HEAD_FIELDS`] of the header block, raw.
    pub header: Vec<u8>,
}

/// The headers [`DraftsFolder::heads`] carries: those the reconcile links a
/// copy to a file by, and none of the `X-Mailypoppins-Draft-Source` chunks,
/// up to 64 KiB per copy, which only [`DraftsFolder::fetch`] brings.
pub const HEAD_FIELDS: [&str; 6] = [
    "Message-ID",
    crate::send::DRAFT_ID_HEADER,
    "Subject",
    "To",
    "Cc",
    "In-Reply-To",
];

/// The `UID FETCH` items of [`DraftsFolder::heads`] over IMAP.
fn heads_query() -> String {
    format!(
        "(UID BODY.PEEK[HEADER.FIELDS ({})])",
        HEAD_FIELDS.join(" ").to_uppercase()
    )
}

/// The server Drafts folder of one account.
///
/// [`DraftsFolder::select`] comes first and names the folder every later call
/// acts on. A message flagged `\Deleted` is not there for any of them: a copy
/// a delete without `UIDPLUS` left flagged is gone as far as the mirror cares.
pub trait DraftsFolder {
    /// `SELECT` the folder.
    fn select(&mut self, mailbox: &str) -> impl Future<Output = Result<FolderInfo>>;

    /// `APPEND` a copy with `(\Draft \Seen)`. Success is the server's
    /// acknowledgement, and the answer is the new copy's UID when the server
    /// named it with `APPENDUID` under the selected folder's UIDVALIDITY
    /// (PERSO-202); `None` from a server without UIDPLUS, whose new copy is
    /// found with [`DraftsFolder::uids_of`].
    fn append(&mut self, raw: &[u8]) -> impl Future<Output = Result<Option<u32>>>;

    /// The UIDs of every copy carrying `message_id`, ascending.
    fn uids_of(&mut self, message_id: &str) -> impl Future<Output = Result<Vec<u32>>>;

    /// Remove the copies `uids` names: `\Deleted` and, with `UIDPLUS`,
    /// `UID EXPUNGE` of exactly those.
    fn delete(&mut self, uids: &[u32]) -> impl Future<Output = Result<()>>;

    /// Remove the copies `uids` names as a claim, and answer which of them
    /// this session removed: the UIDs whose untagged `EXPUNGE` it saw in
    /// answer to its own `UID EXPUNGE`. A copy another session removed first
    /// is in neither list of the answer; one edited in place since it was
    /// found is left and named in [`Claim::edited`]. Needs `UIDPLUS`, and refuses without it, since a
    /// plain `EXPUNGE` would also take what another client flagged.
    ///
    /// An error may come after the copies were flagged or removed, so it says
    /// nothing about whether they are still there.
    ///
    /// What a send of a mirrored draft takes the draft's server copy with
    /// before it submits ([`super::send_guard`]), so mp on two machines
    /// sending one draft cannot both go ahead.
    fn claim(&mut self, uids: &[u32]) -> impl Future<Output = Result<Claim>>;

    /// Every message of the folder, by its [`HEAD_FIELDS`].
    fn heads(&mut self) -> impl Future<Output = Result<Vec<ServerHead>>>;

    /// One message whole, `None` when the UID is gone.
    fn fetch(&mut self, uid: u32) -> impl Future<Output = Result<Option<Vec<u8>>>>;

    /// Whether the copy `newer` is an edit, saved after the copy `linked` was
    /// written, of a message that existed before it: another client editing
    /// an older copy at the moment mp replaced it, so nothing says `newer`
    /// holds what `linked` holds and the reconcile keeps the local text as a
    /// conflict copy. Only a folder whose messages are edited in place can
    /// tell (Graph, PERSO-182); an IMAP message never changes, and the
    /// default answers `false`.
    fn concurrent_edit(&self, linked: u32, newer: u32) -> Result<bool> {
        let _ = (linked, newer);
        Ok(false)
    }
}

/// `<id>` without its brackets and surrounding space, which is how two
/// spellings of one `Message-ID` compare.
pub fn bare_message_id(message_id: &str) -> &str {
    message_id
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim()
}

/// A header's value in a raw header block, unfolded, `None` when absent.
pub fn header_value(header: &[u8], name: &str) -> Option<String> {
    let (headers, _) = mailparse::parse_headers(header).ok()?;
    headers
        .iter()
        .find(|h| h.get_key().eq_ignore_ascii_case(name))
        .map(|h| h.get_value().trim().to_string())
        .filter(|v| !v.is_empty())
}

/// The folder over a session borrowed from the account's IMAP pool.
///
/// One session for the whole run, borrowed on first use and returned when the
/// folder is dropped; a failed command poisons it, as every pooled op does,
/// because a half-read answer would be the next borrower's.
pub struct ImapDraftsFolder {
    config: ImapConfig,
    session: Option<PooledSession>,
    mailbox: Option<String>,
    uidplus: bool,
    uidvalidity: u32,
}

impl ImapDraftsFolder {
    pub fn new(config: ImapConfig) -> ImapDraftsFolder {
        ImapDraftsFolder {
            config,
            session: None,
            mailbox: None,
            uidplus: false,
            uidvalidity: 0,
        }
    }

    /// The folder's session, checked out afresh after a failed command
    /// dropped the last one and then given the drafts folder selected
    /// before, so a command after a failure runs in it again (PERSO-415).
    ///
    /// The folder selected again must carry the UIDVALIDITY its last
    /// [`DraftsFolder::select`] read: the caller still holds UIDs of that
    /// numbering, which under another would name other messages. Under
    /// another the command fails and the session is not kept, so every
    /// later command of the borrow fails too and the next pass's
    /// [`DraftsFolder::select`] compares the folder with the stored row
    /// (PERSO-418).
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

    /// The folder's session, checked out afresh after a failed command
    /// dropped the last one, with no folder selected again: what a
    /// [`DraftsFolder::select`] runs on, which selects one itself and
    /// reads its UIDVALIDITY anew.
    async fn unselected(&mut self) -> Result<&mut PooledSession> {
        if self.session.is_none() {
            self.session = Some(crate::imap_client::checkout(&self.config).await?);
        }
        Ok(self.session.as_mut().expect("checked out just now"))
    }

    fn mailbox(&self) -> Result<String> {
        self.mailbox
            .clone()
            .ok_or_else(|| anyhow!("the drafts folder was used before it was selected"))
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

impl DraftsFolder for ImapDraftsFolder {
    async fn select(&mut self, mailbox: &str) -> Result<FolderInfo> {
        let result = async {
            let pooled = self.unselected().await?;
            let uidplus = pooled.caps().uidplus;
            let selected = pooled.command().select(mailbox).await.map_err(|e| {
                crate::imap_client::words::keeping_silence(
                    &e,
                    anyhow!(
                        "Failed to select {mailbox}: {}",
                        crate::imap_client::words::server_words(&e)
                    ),
                )
            })?;
            Ok(FolderInfo {
                uidvalidity: selected.uid_validity.unwrap_or_default(),
                uidplus,
            })
        }
        .await;
        let info = self.settle(result)?;
        self.mailbox = Some(mailbox.to_string());
        self.uidplus = info.uidplus;
        self.uidvalidity = info.uidvalidity;
        Ok(info)
    }

    async fn append(&mut self, raw: &[u8]) -> Result<Option<u32>> {
        let mailbox = self.mailbox()?;
        let result = async {
            let session = self.pooled().await?.command();
            crate::imap_client::append_with_uid(session, &mailbox, "(\\Draft \\Seen)", raw)
                .await
                .map_err(|e| anyhow!("Failed to APPEND to '{mailbox}': {e}"))
        }
        .await;
        let uidvalidity = self.uidvalidity;
        Ok(self
            .settle(result)?
            .filter(|new| new.uidvalidity == uidvalidity)
            .map(|new| new.uid))
    }

    async fn uids_of(&mut self, message_id: &str) -> Result<Vec<u32>> {
        let query = format!(
            "UNDELETED HEADER Message-ID \"{}\"",
            bare_message_id(message_id).replace('"', "")
        );
        let result = async {
            let found = self
                .pooled()
                .await?
                .command()
                .uid_search_checked(&query)
                .await
                .map_err(|e| {
                    crate::imap_client::words::keeping_silence(
                        &e,
                        anyhow!(
                            "UID SEARCH in the drafts folder failed: {}",
                            crate::imap_client::words::server_words(&e)
                        ),
                    )
                })?;
            let mut uids: Vec<u32> = found.into_iter().collect();
            uids.sort_unstable();
            Ok(uids)
        }
        .await;
        self.settle(result)
    }

    async fn delete(&mut self, uids: &[u32]) -> Result<()> {
        if uids.is_empty() {
            return Ok(());
        }
        let set = uids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let uidplus = self.uidplus;
        let result = async {
            let session = self.pooled().await?.command();
            session
                .uid_store_checked(&set, "+FLAGS (\\Deleted)")
                .await
                .map_err(|e| {
                    crate::imap_client::words::keeping_silence(
                        &e,
                        anyhow!(
                            "Failed to flag {set} deleted: {}",
                            crate::imap_client::words::server_words(&e)
                        ),
                    )
                })?;
            if uidplus {
                session.uid_expunge_checked(&set).await.map_err(|e| {
                    crate::imap_client::words::keeping_silence(
                        &e,
                        anyhow!(
                            "Failed to expunge {set}: {}",
                            crate::imap_client::words::server_words(&e)
                        ),
                    )
                })?;
            }
            Ok(())
        }
        .await;
        self.settle(result)
    }

    async fn claim(&mut self, uids: &[u32]) -> Result<Claim> {
        if uids.is_empty() {
            return Ok(Claim::default());
        }
        if !self.uidplus {
            return Err(anyhow!(
                "the server does not offer UIDPLUS, so a draft's server copy cannot be \
                 removed by its UID alone"
            ));
        }
        let result = async {
            let session = self.pooled().await?.command();
            claim_on(session, uids).await
        }
        .await;
        Ok(Claim {
            removed: self.settle(result)?,
            edited: Vec::new(),
        })
    }

    async fn heads(&mut self) -> Result<Vec<ServerHead>> {
        let result = async {
            let session = self.pooled().await?.command();
            let undeleted = session.uid_search_checked("UNDELETED").await.map_err(|e| {
                crate::imap_client::words::keeping_silence(
                    &e,
                    anyhow!(
                        "UID SEARCH in the drafts folder failed: {}",
                        crate::imap_client::words::server_words(&e)
                    ),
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
                .uid_fetch_checked(&set, &heads_query())
                .await
                .map_err(|e| {
                    crate::imap_client::words::keeping_silence(
                        &e,
                        anyhow!(
                            "Failed to fetch the drafts' headers: {}",
                            crate::imap_client::words::server_words(&e)
                        ),
                    )
                })?;
            let mut headers: HashMap<u32, Vec<u8>> = fetched
                .iter()
                .filter_map(|msg| Some((msg.uid?, msg.header()?)))
                .map(|(uid, header)| match header {
                    // A draft with none of the fields has a header all the same.
                    [] => (uid, b"\r\n".to_vec()),
                    header => (uid, header.to_vec()),
                })
                .collect();
            Ok(uids
                .into_iter()
                .map(|uid| ServerHead {
                    uid,
                    header: headers.remove(&uid).unwrap_or_default(),
                })
                .collect())
        }
        .await;
        self.settle(result)
    }

    async fn fetch(&mut self, uid: u32) -> Result<Option<Vec<u8>>> {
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
                            "Failed to fetch draft {uid}: {}",
                            crate::imap_client::words::server_words(&e)
                        ),
                    )
                })?;
            // The answer that carries the bytes: a flag update of the same
            // copy the server sent unasked (RFC 3501 7.4.2) may come first
            // and carries none (PERSO-364).
            Ok(fetched
                .iter()
                .filter(|msg| msg.uid == Some(uid))
                .find_map(|msg| msg.body())
                .map(<[u8]>::to_vec))
        }
        .await;
        self.settle(result)
    }
}

/// How many `UID FETCH`es a claim reads its copies' sequence numbers with
/// before it gives up on a folder another client keeps expunging in.
const CLAIM_FETCH_ATTEMPTS: usize = 4;

/// [`DraftsFolder::claim`] on a session with the folder selected and
/// `UIDPLUS`: `UID STORE +FLAGS.SILENT (\Deleted)`, a `UID FETCH` of each
/// copy's sequence number, then `UID EXPUNGE`, whose untagged `EXPUNGE`s
/// [`claimed_by_expunges`] matches against those numbers.
///
/// The numbers must be the ones the server holds when the `UID EXPUNGE`
/// starts. An `EXPUNGE` another client caused during the `UID FETCH` is in the
/// fetch's answer, with nothing to say whether it came before or after the
/// copies' `FETCH` lines; a fetch that saw one is read again, until one
/// completes without any, so a renumbering below a copy is never missed and
/// its own `EXPUNGE` taken for someone else's.
///
/// Every command here is a checked one ([`crate::imap_client::checked`]),
/// which reads its own untagged answers and hands none to the session's
/// unsolicited channel, so what an earlier `async-imap` command (the
/// folder's `SELECT`) left queued there is never read as a renumbering.
async fn claim_on<T>(session: &mut async_imap::Session<T>, uids: &[u32]) -> Result<Vec<u32>>
where
    T: AsyncRead + AsyncWrite + Unpin + fmt::Debug + Send,
{
    let set = uids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    session
        .uid_store_checked(&set, "+FLAGS.SILENT (\\Deleted)")
        .await
        .map_err(|e| {
            crate::imap_client::words::keeping_silence(
                &e,
                anyhow!(
                    "Failed to flag {set} deleted: {}",
                    crate::imap_client::words::server_words(&e)
                ),
            )
        })?;
    let mut pending: Option<Vec<(u32, u32)>> = None;
    for _ in 0..CLAIM_FETCH_ATTEMPTS {
        // An expunge reported during the STORE is in the numbers this fetch
        // reads, so it does not count.
        let answer =
            crate::imap_client::checked::answer_of(session, &format!("UID FETCH {set} (UID)"))
                .await
                .map_err(|e| {
                    crate::imap_client::words::keeping_silence(
                        &e,
                        anyhow!(
                            "Failed to fetch {set}: {}",
                            crate::imap_client::words::server_words(&e)
                        ),
                    )
                })?;
        // The fetch's own answer carries an EXPUNGE another client caused
        // during it.
        if !crate::imap_client::checked::expunges(&answer).is_empty() {
            continue;
        }
        pending = Some(
            crate::imap_client::checked::fetches(answer)
                .iter()
                .filter_map(|msg| Some((msg.message, msg.uid?)))
                .filter(|(_, uid)| uids.contains(uid))
                .collect(),
        );
        break;
    }
    let Some(mut pending) = pending else {
        return Err(anyhow!(
            "another client expunged in the folder during each of {CLAIM_FETCH_ATTEMPTS} reads \
             of {set}'s sequence numbers, which were flagged deleted but not expunged"
        ));
    };
    let expunged = session.uid_expunge_checked(&set).await.map_err(|e| {
        crate::imap_client::words::keeping_silence(
            &e,
            anyhow!(
                "Failed to expunge {set}: {}",
                crate::imap_client::words::server_words(&e)
            ),
        )
    })?;
    Ok(claimed_by_expunges(&mut pending, &expunged))
}

/// The UIDs among `pending` (sequence number, UID) that the untagged
/// `EXPUNGE` responses `expunged` removed, in the order the server sent them.
///
/// Each `EXPUNGE n` renumbers every message above `n` down by one at once
/// (RFC 3501, 7.4.1), so a copy is matched by its sequence number as the
/// expunges before it left it, and an expunge of some other message below it
/// (another client's, reported during this command) moves it down rather
/// than being taken for it.
fn claimed_by_expunges(pending: &mut Vec<(u32, u32)>, expunged: &[u32]) -> Vec<u32> {
    let mut claimed = Vec::new();
    for &seq in expunged {
        if let Some(at) = pending.iter().position(|(s, _)| *s == seq) {
            claimed.push(pending.remove(at).1);
        }
        for (s, _) in pending.iter_mut() {
            if *s > seq {
                *s -= 1;
            }
        }
    }
    claimed.sort_unstable();
    claimed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An expunge reported for another message below a copy moves the copy
    /// down one; the copy is claimed only by the expunge of its own number.
    #[test]
    fn a_claim_follows_the_renumbering_of_each_expunge() {
        // Copies 120 at 5 and 130 at 9; another client's message at 3 goes
        // first, then 5 (now 4), then 9 (now 8, then 7).
        let mut pending = vec![(5, 120), (9, 130)];
        assert_eq!(
            claimed_by_expunges(&mut pending, &[3, 4, 7]),
            vec![120, 130]
        );
        // Only another client's expunge, at the copy's old number after a
        // shift: not this session's claim.
        let mut pending = vec![(5, 120)];
        assert_eq!(
            claimed_by_expunges(&mut pending, &[2, 5]),
            Vec::<u32>::new()
        );
        let mut pending = vec![(5, 120)];
        assert_eq!(claimed_by_expunges(&mut pending, &[]), Vec::<u32>::new());
    }

    /// A server played from a script: each command line written takes the
    /// next reply, its `{tag}` replaced by the command's tag, and a read past
    /// the last reply is the connection closing.
    #[derive(Debug)]
    struct Scripted {
        replies: std::collections::VecDeque<String>,
        written: Vec<u8>,
        out: std::collections::VecDeque<u8>,
    }

    impl AsyncRead for Scripted {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            buf: &mut [u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            let n = buf.len().min(self.out.len());
            for (slot, byte) in buf.iter_mut().zip(self.out.drain(..n)) {
                *slot = byte;
            }
            std::task::Poll::Ready(Ok(n))
        }
    }

    impl AsyncWrite for Scripted {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            self.written.extend_from_slice(buf);
            while let Some(end) = self.written.windows(2).position(|w| w == b"\r\n") {
                let line: Vec<u8> = self.written.drain(..end + 2).collect();
                let line = String::from_utf8_lossy(&line).to_string();
                let tag = line.split(' ').next().unwrap_or_default().to_string();
                if let Some(reply) = self.replies.pop_front() {
                    let reply = reply.replace("{tag}", &tag);
                    self.out.extend(reply.into_bytes());
                }
            }
            std::task::Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// A logged-in session on a [`Scripted`] server whose replies after the
    /// `LOGIN`'s are `replies`.
    fn scripted(replies: &[&str]) -> async_imap::Session<Scripted> {
        let mut all = vec!["{tag} OK LOGIN completed\r\n".to_string()];
        all.extend(replies.iter().map(|r| r.to_string()));
        let stream = Scripted {
            replies: all.into(),
            written: Vec::new(),
            out: Default::default(),
        };
        futures::executor::block_on(async_imap::Client::new(stream).login("me", "pw"))
            .map_err(|(e, _)| e)
            .expect("the scripted login")
    }

    const STORED: &str = "{tag} OK STORE completed\r\n";

    /// Another client expunges a message below the copy while the claim
    /// reads the copy's number: the read is done again, so the copy's own
    /// `EXPUNGE`, one lower, is still recognised as this session's.
    #[test]
    fn an_expunge_below_the_copy_during_the_fetch_still_claims_it() {
        let mut session = scripted(&[
            STORED,
            "* 5 FETCH (UID 120)\r\n* 3 EXPUNGE\r\n{tag} OK FETCH completed\r\n",
            "* 4 FETCH (UID 120)\r\n{tag} OK FETCH completed\r\n",
            "* 4 EXPUNGE\r\n{tag} OK EXPUNGE completed\r\n",
        ]);
        let claimed = futures::executor::block_on(claim_on(&mut session, &[120])).unwrap();
        assert_eq!(claimed, vec![120]);
    }

    /// What earlier commands left queued, an `EXPUNGE` among them and enough
    /// to fill the channel, is neither taken for a renumbering during the
    /// claim nor stops one from being heard.
    ///
    /// Queued by a `SELECT`, an `async-imap` command that still hands every
    /// untagged answer it does not read itself to the channel, as the claim's
    /// own `SELECT` in [`ImapDraftsFolder`] does; the checked commands keep
    /// theirs ([`crate::imap_client::checked`]). The `SELECT` reads `EXISTS`
    /// itself, so the filler is `FETCH` lines, which it hands on.
    #[test]
    fn a_claim_starts_from_an_empty_unsolicited_queue() {
        let mut select = "* 2 EXPUNGE\r\n".to_string();
        for _ in 0..120 {
            select.push_str("* 9 FETCH (FLAGS (\\Seen))\r\n");
        }
        select.push_str("{tag} OK [READ-WRITE] SELECT completed\r\n");
        let mut session = scripted(&[
            &select,
            STORED,
            "* 5 FETCH (UID 120)\r\n* 3 EXPUNGE\r\n{tag} OK FETCH completed\r\n",
            "* 4 FETCH (UID 120)\r\n{tag} OK FETCH completed\r\n",
            "* 4 EXPUNGE\r\n{tag} OK EXPUNGE completed\r\n",
        ]);
        futures::executor::block_on(session.select("Drafts")).unwrap();
        let claimed = futures::executor::block_on(claim_on(&mut session, &[120])).unwrap();
        assert_eq!(claimed, vec![120]);

        // Only stale ones: one read is enough.
        let mut session = scripted(&[
            "* 2 EXPUNGE\r\n{tag} OK [READ-WRITE] SELECT completed\r\n",
            STORED,
            "* 5 FETCH (UID 120)\r\n{tag} OK FETCH completed\r\n",
            "* 5 EXPUNGE\r\n{tag} OK EXPUNGE completed\r\n",
        ]);
        futures::executor::block_on(session.select("Drafts")).unwrap();
        let claimed = futures::executor::block_on(claim_on(&mut session, &[120])).unwrap();
        assert_eq!(claimed, vec![120]);
    }

    /// A folder that renumbers during every read gives no number to match,
    /// so the claim fails rather than guess; a connection that drops once the
    /// copy is flagged claims nothing (`async-imap` ends a stream at EOF
    /// without an error), which the guard refuses the same way.
    #[test]
    fn a_claim_without_a_steady_number_or_a_connection_fails() {
        let moving = "* 5 FETCH (UID 120)\r\n* 1 EXPUNGE\r\n{tag} OK FETCH completed\r\n";
        let mut replies = vec![STORED];
        replies.extend([moving; CLAIM_FETCH_ATTEMPTS]);
        let mut session = scripted(&replies);
        let failed = futures::executor::block_on(claim_on(&mut session, &[120])).unwrap_err();
        assert!(failed.to_string().contains("expunged"), "{failed:#}");

        let mut session = scripted(&[STORED]);
        let dropped = futures::executor::block_on(claim_on(&mut session, &[120]));
        assert!(dropped.as_ref().map_or(true, Vec::is_empty), "{dropped:?}");
    }

    /// A flag update the server sends unasked ahead of the draft's bytes
    /// (RFC 3501 7.4.2), as Gmail does when another client touches the
    /// copy, is not the answer: the fetch still reads the bytes the server
    /// holds (PERSO-364).
    #[tokio::test]
    async fn a_flag_update_ahead_of_the_bytes_is_not_the_drafts_answer() {
        use crate::imap_client::fake_imap::{LoginPolicy, RejectingImapServer};
        let raw = b"Message-ID: <draft@example.com>\r\nSubject: a draft\r\n\r\nthe body\r\n";
        let server = RejectingImapServer::start_with(LoginPolicy::Accept);
        server.set_folders(Vec::new());
        server.set_mail("Drafts", 5, vec![(1, raw.to_vec())]);
        server.set_flags("Drafts", 1, &["\\Draft"]);
        server.report_flags_of(&[1], true);
        let mut folder = ImapDraftsFolder::new(ImapConfig {
            account: format!("drafts-{}", server.port()),
            host: "127.0.0.1".into(),
            port: server.port(),
            username: format!("drafts-{}@example.com", server.port()),
            password: "drafts".into(),
            accept_invalid_certs: true,
            fetch_concurrency: 1,
            body_fetch_deadline_secs: 30,
        });
        folder.select("Drafts").await.expect("selected");
        assert_eq!(
            folder.fetch(1).await.expect("fetched"),
            Some(raw.to_vec()),
            "the copy's bytes, not the flag update before them"
        );
    }

    /// The folder hands its session back to the pool once its commands
    /// were answered, and drops it when it is dropped with one cut off
    /// mid-answer, as a reconcile under a timeout is (PERSO-415).
    #[tokio::test]
    async fn a_drafts_folder_cut_off_mid_command_does_not_pool_its_session() {
        use crate::imap_client::fake_imap::Silence;
        use crate::imap_client::silence_tests::{config, logins_after_a_cut, server};
        let server = server();
        server.set_mail("Drafts", 5, Vec::new());
        let config = config(&server);

        let mut answered = ImapDraftsFolder::new(config.clone());
        answered.select("Drafts").await.expect("selected");
        answered.heads().await.expect("listed");
        drop(answered);
        let logins = server.logins();
        drop(
            crate::imap_client::checkout(&config)
                .await
                .expect("a session"),
        );
        assert_eq!(server.logins(), logins, "the answered session was pooled");

        let mut cut = ImapDraftsFolder::new(config.clone());
        let added = logins_after_a_cut(&server, &config, Silence::Select, async move {
            cut.select("Drafts").await
        })
        .await;
        assert_eq!(added, 1, "the session cut off mid-SELECT was lent again");
    }

    /// A failed command drops the folder's session, and the next command
    /// runs on a fresh one with the drafts folder selected again, as the
    /// notes folder's does (PERSO-415).
    #[tokio::test]
    async fn a_drafts_command_after_a_failed_one_runs_in_the_selected_folder() {
        use crate::imap_client::silence_tests::{config, server};
        let raw = b"Message-ID: <draft@example.com>\r\nSubject: a draft\r\n\r\nthe body\r\n";
        let server = server();
        server.set_mail("Drafts", 5, vec![(1, raw.to_vec())]);
        let mut folder = ImapDraftsFolder::new(config(&server));
        folder.select("Drafts").await.expect("selected");

        server.refuse("SEARCH", Some("NO search refused"));
        folder
            .uids_of("<draft@example.com>")
            .await
            .expect_err("the refused search fails");
        server.refuse("SEARCH", None);

        let logins = server.logins();
        assert_eq!(
            folder
                .uids_of("<draft@example.com>")
                .await
                .expect("searched"),
            vec![1],
            "the search after the failure ran in the drafts folder"
        );
        assert_eq!(server.logins(), logins + 1, "on a fresh session");
    }

    /// The `UID STORE` and `UID EXPUNGE` lines the server read from
    /// `from` on.
    fn removals_since(
        server: &crate::imap_client::fake_imap::RejectingImapServer,
        from: usize,
    ) -> Vec<String> {
        server.commands()[from..]
            .iter()
            .filter(|line| {
                let line = line.to_ascii_uppercase();
                line.starts_with("UID STORE") || line.starts_with("UID EXPUNGE")
            })
            .cloned()
            .collect()
    }

    /// A drafts folder that comes back under another UIDVALIDITY when a
    /// fresh session selects it again after a failed command numbers its
    /// messages anew, so a UID read before the failure names no copy of
    /// it: the next command fails before it sends anything by UID
    /// (PERSO-418).
    #[tokio::test]
    async fn a_drafts_command_after_a_failed_one_refuses_a_new_uidvalidity() {
        use crate::imap_client::silence_tests::{config, server};
        let raw = b"Message-ID: <draft@example.com>\r\nSubject: a draft\r\n\r\nthe body\r\n";
        let other = b"Message-ID: <other@example.com>\r\nSubject: another\r\n\r\nother\r\n";
        let server = server();
        server.set_mail("Drafts", 1, vec![(1, raw.to_vec())]);
        let mut folder = ImapDraftsFolder::new(config(&server));
        folder.select("Drafts").await.expect("selected");

        server.refuse("SEARCH", Some("NO search refused"));
        folder
            .uids_of("<draft@example.com>")
            .await
            .expect_err("the refused search fails");
        server.refuse("SEARCH", None);
        server.set_mail("Drafts", 2, vec![(1, other.to_vec())]);

        let sent = server.commands().len();
        let failed = folder
            .delete(&[1])
            .await
            .expect_err("a UID of the old numbering is not removed");
        assert!(failed.to_string().contains("UIDVALIDITY"), "{failed:#}");
        folder
            .delete(&[1])
            .await
            .expect_err("nor by the command after it");
        assert_eq!(removals_since(&server, sent), Vec::<String>::new());
        assert_eq!(server.contents("Drafts").len(), 1, "the other copy stays");
    }

    /// The same UIDVALIDITY on the fresh session's SELECT is the folder
    /// seen before, and the command runs (PERSO-418).
    #[tokio::test]
    async fn a_drafts_command_after_a_failed_one_runs_under_the_same_uidvalidity() {
        use crate::imap_client::silence_tests::{config, server};
        let raw = b"Message-ID: <draft@example.com>\r\nSubject: a draft\r\n\r\nthe body\r\n";
        let server = server();
        server.set_mail("Drafts", 1, vec![(1, raw.to_vec())]);
        let mut folder = ImapDraftsFolder::new(config(&server));
        folder.select("Drafts").await.expect("selected");

        server.refuse("SEARCH", Some("NO search refused"));
        folder
            .uids_of("<draft@example.com>")
            .await
            .expect_err("the refused search fails");
        server.refuse("SEARCH", None);

        let sent = server.commands().len();
        folder.delete(&[1]).await.expect("removed");
        assert_eq!(removals_since(&server, sent).len(), 2, "STORE and EXPUNGE");
        assert!(server.contents("Drafts").is_empty(), "the copy is gone");
    }

    /// A copy the search names and the header fetch leaves out is listed
    /// without a header, so the reconcile does not take it for one that left
    /// the folder; a copy that has none of the headers is not such a gap.
    #[tokio::test]
    async fn a_copy_whose_header_the_server_left_out_is_listed_without_one() {
        use crate::imap_client::silence_tests::{config, server};
        let linked = b"Message-ID: <draft@example.com>\r\nSubject: a draft\r\n\r\nbody\r\n";
        let bare = b"Subject: written elsewhere\r\n\r\nbody\r\n";
        let server = server();
        server.set_mail(
            "Drafts",
            5,
            vec![
                (1, linked.to_vec()),
                (2, bare.to_vec()),
                (3, linked.to_vec()),
            ],
        );
        server.skip_headers_of(3);
        let mut folder = ImapDraftsFolder::new(config(&server));
        folder.select("Drafts").await.expect("selected");
        let heads = folder.heads().await.expect("listed");
        let listed: Vec<(u32, bool)> = heads
            .iter()
            .map(|head| (head.uid, head.header.is_empty()))
            .collect();
        assert_eq!(listed, vec![(1, false), (2, false), (3, true)]);
    }

    /// The listing asks for the linking headers by name, so the draft source
    /// a copy carries never rides along.
    #[test]
    fn the_listing_fetches_only_the_linking_headers() {
        let query = heads_query();
        assert!(
            query.starts_with("(UID BODY.PEEK[HEADER.FIELDS ("),
            "{query}"
        );
        for field in HEAD_FIELDS {
            assert!(query.contains(&field.to_uppercase()), "{field} in {query}");
        }
        assert!(!query
            .to_uppercase()
            .contains(&super::super::carrier::SOURCE_HEADER.to_uppercase()));
    }
}

/// An in-memory Drafts folder for the mirror's tests: every operation the
/// trait has, a log of the mutating ones, and switches that make one fail.
#[cfg(test)]
pub mod fake {
    use super::*;

    /// One message of the fake folder.
    #[derive(Clone, Debug)]
    pub struct Copy {
        pub uid: u32,
        pub raw: Vec<u8>,
        pub deleted: bool,
    }

    #[derive(Debug)]
    pub struct FakeFolder {
        pub name: String,
        pub uidvalidity: u32,
        pub uidplus: bool,
        pub next_uid: u32,
        pub copies: Vec<Copy>,
        /// `append`, `delete <uids>`, in order.
        pub log: Vec<String>,
        pub fail_append: bool,
        pub fail_select: bool,
        /// UIDs a listing does not show, as a server that answered a
        /// `SEARCH` without them for one round would.
        pub hidden: Vec<u32>,
        /// UIDs whose header a listing does not hold, as a `FETCH` that
        /// answered fewer messages than the `SEARCH` before it.
        pub unread: Vec<u32>,
        /// A file and the text appended to it at the next `fetch`: a save in
        /// the editor while the mirror waits on the network.
        pub touch_on_fetch: Option<(std::path::PathBuf, String)>,
        /// Another session expunges the copies a `claim` names just before
        /// this one's `UID EXPUNGE`: mp on the other machine sending the
        /// same draft at the same moment.
        pub claimed_elsewhere: bool,
        /// A `claim` removes the copies it names and then fails: the
        /// connection dropping after the `UID EXPUNGE`.
        pub fail_claim: bool,
        /// A `claim` fails before it touches anything: the connection
        /// dropping before the `UID STORE`.
        pub fail_claim_untouched: bool,
    }

    impl Default for FakeFolder {
        fn default() -> Self {
            FakeFolder {
                name: "Drafts".to_string(),
                uidvalidity: 7,
                uidplus: true,
                next_uid: 100,
                copies: Vec::new(),
                log: Vec::new(),
                fail_append: false,
                fail_select: false,
                hidden: Vec::new(),
                unread: Vec::new(),
                touch_on_fetch: None,
                claimed_elsewhere: false,
                fail_claim: false,
                fail_claim_untouched: false,
            }
        }
    }

    impl FakeFolder {
        /// Put a message in the folder as another client would, returning its
        /// UID.
        pub fn put(&mut self, raw: &[u8]) -> u32 {
            let uid = self.next_uid;
            self.next_uid += 1;
            self.copies.push(Copy {
                uid,
                raw: raw.to_vec(),
                deleted: false,
            });
            uid
        }

        /// The copies a client sees: not flagged deleted.
        pub fn live(&self) -> Vec<&Copy> {
            self.copies.iter().filter(|c| !c.deleted).collect()
        }

        /// The copies a listing shows: live and not hidden.
        fn listed(&self) -> Vec<&Copy> {
            self.live()
                .into_iter()
                .filter(|c| !self.hidden.contains(&c.uid))
                .collect()
        }

        pub fn remove(&mut self, uid: u32) {
            self.copies.retain(|c| c.uid != uid);
        }
    }

    impl DraftsFolder for FakeFolder {
        async fn select(&mut self, mailbox: &str) -> Result<FolderInfo> {
            if self.fail_select {
                return Err(anyhow!("the fake server refused SELECT"));
            }
            assert_eq!(mailbox, self.name, "the mirror selects the drafts folder");
            Ok(FolderInfo {
                uidvalidity: self.uidvalidity,
                uidplus: self.uidplus,
            })
        }

        async fn append(&mut self, raw: &[u8]) -> Result<Option<u32>> {
            if self.fail_append {
                return Err(anyhow!("the fake server refused APPEND"));
            }
            self.log.push("append".to_string());
            let uid = self.put(raw);
            Ok(self.uidplus.then_some(uid))
        }

        async fn uids_of(&mut self, message_id: &str) -> Result<Vec<u32>> {
            let wanted = bare_message_id(message_id).to_string();
            Ok(self
                .listed()
                .iter()
                .filter(|c| {
                    header_value(&c.raw, "Message-ID")
                        .is_some_and(|mid| bare_message_id(&mid) == wanted)
                })
                .map(|c| c.uid)
                .collect())
        }

        async fn delete(&mut self, uids: &[u32]) -> Result<()> {
            self.log.push(format!("delete {uids:?}"));
            let uidplus = self.uidplus;
            for copy in &mut self.copies {
                if uids.contains(&copy.uid) {
                    copy.deleted = true;
                }
            }
            if uidplus {
                self.copies
                    .retain(|c| !(c.deleted && uids.contains(&c.uid)));
            }
            Ok(())
        }

        async fn claim(&mut self, uids: &[u32]) -> Result<Claim> {
            if !self.uidplus {
                return Err(anyhow!("the fake server offers no UIDPLUS"));
            }
            if self.fail_claim_untouched {
                return Err(anyhow!(
                    "the fake server dropped the connection before the STORE"
                ));
            }
            self.log.push(format!("claim {uids:?}"));
            let present: Vec<u32> = self
                .live()
                .iter()
                .map(|c| c.uid)
                .filter(|uid| uids.contains(uid))
                .collect();
            self.copies.retain(|c| !uids.contains(&c.uid));
            if self.fail_claim {
                return Err(anyhow!("the fake server dropped the connection"));
            }
            if self.claimed_elsewhere {
                return Ok(Claim::default());
            }
            Ok(Claim {
                removed: present,
                edited: Vec::new(),
            })
        }

        /// The [`HEAD_FIELDS`] of every listed copy, as a server answers
        /// `BODY.PEEK[HEADER.FIELDS (...)]`: those header lines, folds kept,
        /// and the blank line.
        async fn heads(&mut self) -> Result<Vec<ServerHead>> {
            Ok(self
                .listed()
                .iter()
                .map(|c| {
                    if self.unread.contains(&c.uid) {
                        return ServerHead {
                            uid: c.uid,
                            header: Vec::new(),
                        };
                    }
                    let end = c
                        .raw
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                        .map(|at| at + 2)
                        .unwrap_or(c.raw.len());
                    let mut header = Vec::new();
                    let mut keep = false;
                    for line in c.raw[..end].split_inclusive(|b| *b == b'\n') {
                        if !line.starts_with(b" ") && !line.starts_with(b"\t") {
                            let name = line.split(|b| *b == b':').next().unwrap_or_default();
                            keep = HEAD_FIELDS
                                .iter()
                                .any(|f| f.as_bytes().eq_ignore_ascii_case(name));
                        }
                        if keep {
                            header.extend_from_slice(line);
                        }
                    }
                    header.extend_from_slice(b"\r\n");
                    ServerHead { uid: c.uid, header }
                })
                .collect())
        }

        async fn fetch(&mut self, uid: u32) -> Result<Option<Vec<u8>>> {
            if let Some((path, text)) = self.touch_on_fetch.take() {
                let mut bytes = std::fs::read(&path)?;
                bytes.extend_from_slice(text.as_bytes());
                std::fs::write(&path, bytes)?;
            }
            Ok(self
                .listed()
                .iter()
                .find(|c| c.uid == uid)
                .map(|c| c.raw.clone()))
        }
    }
}
