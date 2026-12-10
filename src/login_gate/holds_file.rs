//! The file the list of refused logins is kept in across a restart
//! (PERSO-309): `<data_dir>/login-holds.json`, one per daemon.
//!
//! It lies in the data directory beside the stores and not in one: a row is
//! a user name and a secret, which two accounts may share, and a store is
//! one account's and is dropped and rebuilt, which must not forget a hold.
//! It is replaced atomically, private to the user, the way the notes and
//! the blocked senders are, and its rows are taken up once, when the daemon
//! starts.
//!
//! Two daemons may run over one data directory for a moment, one stopping
//! while the next starts, so a save is not the list written whole: under the
//! lock `login-holds.lock` beside the file it reads the file, puts in the
//! rows its list stepped or ended since its last save, tells the rows it
//! learnt something else about to the file's own if it still has them, and
//! leaves the others as they are ([`update`]). A row the other daemon wrote
//! meanwhile is taken up by the daemon that starts next.
//!
//! A row is written as the list holds it ([`Kept`]): the identity, the hash
//! of the refused secret, the count of refusals in a row, the time its hold
//! ends on the wall clock, the server's answer, and the logins attempted
//! with the secret, which is what lets the next daemon drop the row once no
//! login presents the secret any more, as this one does. No secret is in
//! it: the hash is the keyed one the list compares ([`super::fingerprint`]),
//! and the key is 32 random bytes that only the secrets backend holds, so
//! testing a guess against the file takes what reading the password itself
//! takes. `key_check` is what that key makes of a fixed text, by which a
//! file written under another key (a data directory copied to another
//! machine, a secrets backend that lost its key) is told from this one's.
//!
//! A file that cannot be read, is no such list or was written under another
//! key is an error for the caller to log and go on from with no rows: a hold
//! is a courtesy to the server, and a daemon that would not start over a
//! broken one moves no mail at all.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use chrono::{DateTime, SecondsFormat, Utc};
use mp_protocol::account::RejectedLogin;
use serde::{Deserialize, Serialize};

use super::{keyed, Login, RowKey};
use crate::config::{PasswordSource, ServerLogin};

/// The version of the file's shape. Another one is no list this daemon
/// reads: there are no migrations before v1.0.
const VERSION: u32 = 1;

/// The text `key_check` is the keyed hash of.
const KEY_CHECK: &str = "mailypoppins login holds";

/// One row of the list as the file keeps it, with the time on the wall
/// clock where the list has it on the monotonic one.
pub(super) struct Kept {
    pub(super) key: RowKey,
    pub(super) in_a_row: u32,
    /// When the hold ends.
    pub(super) until: SystemTime,
    pub(super) refused_at: RejectedLogin,
    pub(super) answer: String,
    pub(super) unanswered: bool,
    /// The logins last attempted with the secret.
    pub(super) logins: Vec<Login>,
}

#[derive(Serialize, Deserialize)]
struct HoldsFile {
    version: u32,
    key_check: String,
    rows: Vec<FileRow>,
}

#[derive(Serialize, Deserialize)]
struct FileRow {
    /// The user name a password login presents, lowercase, or the account
    /// of a sign-in.
    identity: String,
    sign_in: bool,
    /// The keyed hash of the refused secret, base64.
    secret: String,
    in_a_row: u32,
    /// When the hold ends, RFC 3339 in UTC.
    until: String,
    refused_at: RejectedLogin,
    answer: String,
    unanswered: bool,
    logins: Vec<FileLogin>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum FileLogin {
    Imap {
        #[serde(flatten)]
        server: FileServer,
    },
    Smtp {
        #[serde(flatten)]
        server: FileServer,
    },
    Graph {
        account: String,
    },
    Ews {
        #[serde(flatten)]
        server: FileServer,
        password_from: String,
    },
    Caldav {
        #[serde(flatten)]
        server: FileServer,
        password_from: String,
    },
}

#[derive(Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
struct FileServer {
    account: String,
    host: String,
    port: u16,
    username: String,
}

impl FileServer {
    fn of(server: &ServerLogin) -> Self {
        Self {
            account: server.account.clone(),
            host: server.host.clone(),
            port: server.port,
            username: server.username.clone(),
        }
    }

    fn login(self) -> ServerLogin {
        ServerLogin {
            account: self.account,
            host: self.host,
            port: self.port,
            username: self.username,
        }
    }
}

/// The stored password `name` spells, as `[accounts.ews]` does.
fn password_source(name: &str) -> Result<PasswordSource> {
    [PasswordSource::Imap, PasswordSource::Smtp]
        .into_iter()
        .find(|source| source.as_str() == name)
        .with_context(|| format!("'{name}' names no stored password"))
}

impl FileLogin {
    fn of(login: &Login) -> Self {
        match login {
            Login::Imap(server) => FileLogin::Imap {
                server: FileServer::of(server),
            },
            Login::Smtp(server) => FileLogin::Smtp {
                server: FileServer::of(server),
            },
            Login::Graph(account) => FileLogin::Graph {
                account: account.clone(),
            },
            Login::Ews(server, source) => FileLogin::Ews {
                server: FileServer::of(server),
                password_from: source.as_str().to_string(),
            },
            Login::Caldav(server, source) => FileLogin::Caldav {
                server: FileServer::of(server),
                password_from: source.as_str().to_string(),
            },
        }
    }

    fn login(self) -> Result<Login> {
        Ok(match self {
            FileLogin::Imap { server } => Login::Imap(server.login()),
            FileLogin::Smtp { server } => Login::Smtp(server.login()),
            FileLogin::Graph { account } => Login::Graph(account),
            FileLogin::Ews {
                server,
                password_from,
            } => Login::Ews(server.login(), password_source(&password_from)?),
            FileLogin::Caldav {
                server,
                password_from,
            } => Login::Caldav(server.login(), password_source(&password_from)?),
        })
    }
}

impl FileRow {
    fn of(kept: &Kept) -> Self {
        let mut logins: Vec<FileLogin> = kept.logins.iter().map(FileLogin::of).collect();
        logins.sort();
        Self {
            identity: kept.key.identity.clone(),
            sign_in: kept.key.sign_in,
            secret: BASE64.encode(kept.key.secret),
            in_a_row: kept.in_a_row,
            until: DateTime::<Utc>::from(kept.until).to_rfc3339_opts(SecondsFormat::AutoSi, true),
            refused_at: kept.refused_at,
            answer: kept.answer.clone(),
            unanswered: kept.unanswered,
            logins,
        }
    }

    fn kept(self) -> Result<Kept> {
        let secret: [u8; 32] = BASE64
            .decode(&self.secret)
            .ok()
            .and_then(|bytes| bytes.try_into().ok())
            .with_context(|| format!("the row of '{}' holds no hash", self.identity))?;
        let until = DateTime::parse_from_rfc3339(&self.until)
            .with_context(|| format!("the row of '{}' ends at no time", self.identity))?;
        Ok(Kept {
            key: RowKey {
                identity: self.identity,
                sign_in: self.sign_in,
                secret,
            },
            in_a_row: self.in_a_row,
            until: until.into(),
            refused_at: self.refused_at,
            answer: self.answer,
            unanswered: self.unanswered,
            logins: self
                .logins
                .into_iter()
                .map(FileLogin::login)
                .collect::<Result<_>>()?,
        })
    }
}

/// What `key` makes of [`KEY_CHECK`].
fn key_check(key: &[u8; 32]) -> String {
    BASE64.encode(keyed(key, KEY_CHECK))
}

/// The rows `path` keeps, whose secrets are hashed under `key`; a file that
/// is not there keeps none.
pub(super) fn read(path: &Path, key: &[u8; 32]) -> Result<Vec<Kept>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let file: HoldsFile = serde_json::from_slice(&bytes)
        .with_context(|| format!("{} is no list of refused logins", path.display()))?;
    if file.version != VERSION {
        bail!(
            "{} is version {} of the list of refused logins, and this mp reads version {VERSION}",
            path.display(),
            file.version
        );
    }
    if file.key_check != key_check(key) {
        bail!(
            "{} was written under another key than the one the secrets backend holds now",
            path.display()
        );
    }
    file.rows
        .into_iter()
        .map(FileRow::kept)
        .collect::<Result<_>>()
        .with_context(|| format!("{} is no list of refused logins", path.display()))
}

/// The error of an [`update`] that found a file it cannot read as a list
/// and was not told to replace it.
#[derive(Debug)]
pub(super) struct NoList;

impl std::fmt::Display for NoList {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the file of the refused logins is no list any more")
    }
}

/// What a list tells its file at a save.
pub(super) struct Update<'a> {
    /// The file was no list the daemon reads when it started, so nothing of
    /// it stays.
    pub(super) replace: bool,
    /// The rows of the list the file is told about: all of them when it is
    /// replaced, else the ones the list changed or learnt something about.
    pub(super) list: Vec<Kept>,
    /// The rows a server's answer moved since the list's last save, stepped
    /// or ended: a row of `list` among them is written whole, one that is
    /// not in `list` is ended, and a row of `list` that is not among them
    /// only amends the file's ([`amended`]).
    pub(super) changed: &'a HashSet<RowKey>,
    /// How long the save waits for another daemon's save to end before it
    /// gives up: [`LOCK_WAIT`], or longer than any save takes for a test
    /// whose saves are not to give up.
    pub(super) lock_wait: Duration,
}

/// Put what `update` changed into `path`, whose secrets are hashed under
/// `key`, and leave every other row of the file as it is: the rows of
/// another daemon of the data directory, one that is stopping while this
/// one starts, are its own to write and to end. A row the list did not step
/// is never written back, since the other daemon may have ended it on a
/// login the server took: what the list learnt about it reaches the file's
/// row if there still is one.
///
/// The file is read, changed and replaced under the lock beside it, so two
/// daemons that save at once each find the other's rows. A file that is no
/// list any more keeps nothing and is left as it is, with [`NoList`] for
/// the error: the caller comes back with the whole list to replace it.
pub(super) fn update(path: &Path, key: &[u8; 32], update: Update) -> Result<()> {
    let parent = path
        .parent()
        .context("the file of the refused logins has no parent directory")?;
    crate::config::create_private_dir_all(parent)
        .with_context(|| format!("creating {}", parent.display()))?;
    let _lock = lock(&lock_path(path), update.lock_wait)?;
    let theirs = match update.replace {
        true => None,
        false => Some(read(path, key).map_err(|e| e.context(NoList))?),
    };
    let rows: Vec<Kept> = match theirs {
        Some(theirs) => {
            let (stepped, learnt): (Vec<Kept>, Vec<Kept>) = update
                .list
                .into_iter()
                .partition(|row| update.changed.contains(&row.key));
            theirs
                .into_iter()
                .filter(|row| !update.changed.contains(&row.key))
                .map(|row| match learnt.iter().find(|ours| ours.key == row.key) {
                    Some(ours) => amended(row, ours),
                    None => row,
                })
                .chain(stepped)
                .collect()
        }
        None => update.list,
    };
    write(path, key, &rows)
}

/// The file's row `theirs` with what the list learnt about it without
/// stepping it, `ours`: the logins that present the secret, and the end of
/// the hold when the list's is the earlier one of the same step (the user
/// ended it, or a start cut it to its step). A step another daemon recorded
/// since is another count, and keeps its own end.
fn amended(theirs: Kept, ours: &Kept) -> Kept {
    Kept {
        until: match theirs.in_a_row == ours.in_a_row {
            true => theirs.until.min(ours.until),
            false => theirs.until,
        },
        logins: ours.logins.clone(),
        ..theirs
    }
}

/// How long a save waits for another daemon's save to end before it gives
/// up, to be tried again by the next one: a save takes milliseconds, and a
/// stopped process that holds the lock must not stop every login here.
pub(super) const LOCK_WAIT: Duration = Duration::from_millis(500);

/// The lock beside the file `path`, which every save of it takes.
pub(super) fn lock_path(path: &Path) -> PathBuf {
    path.with_extension("lock")
}

/// Take the lock `path` for as long as the answer lives, giving up after
/// `wait`. The file is never unlinked: two savers that each locked another
/// inode under the name would both hold it.
fn lock(path: &Path, wait: Duration) -> Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;

    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    // A wait too long to have an end on this clock never gives up.
    let deadline = Instant::now().checked_add(wait);
    loop {
        // SAFETY: `flock` takes a valid open file descriptor and a flag set;
        // the descriptor is owned by `file` and outlives the call. The lock
        // is the open file description's, so it ends when `file` is dropped
        // and when the process dies.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        let error = std::io::Error::last_os_error();
        let busy = matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
        );
        if !busy {
            return Err(error).with_context(|| format!("locking {}", path.display()));
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            bail!(
                "{} is held by another daemon's save for over {wait:?}",
                path.display()
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Replace `path` with `rows`, whose secrets are hashed under `key`,
/// atomically and private to the user; no row leaves no file.
fn write(path: &Path, key: &[u8; 32], rows: &[Kept]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    if rows.is_empty() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                Err(e).with_context(|| format!("removing {}", path.display()))
            }
            _ => Ok(()),
        };
    }
    let mut rows: Vec<FileRow> = rows.iter().map(FileRow::of).collect();
    rows.sort_by(|a, b| {
        (&a.identity, a.sign_in, &a.secret).cmp(&(&b.identity, b.sign_in, &b.secret))
    });
    let bytes = serde_json::to_vec_pretty(&HoldsFile {
        version: VERSION,
        key_check: key_check(key),
        rows,
    })
    .context("serialising the refused logins")?;
    let tmp = path.with_extension("json.tmp");
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .with_context(|| format!("opening {}", tmp.display()))?;
    let replaced = out
        .write_all(&bytes)
        .and_then(|()| out.sync_all())
        .with_context(|| format!("writing {}", tmp.display()))
        .and_then(|()| {
            std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
        });
    if replaced.is_err() {
        // Nothing reads the temporary file, and the next write truncates
        // it; it is removed so a failed write leaves the directory as it was.
        let _ = std::fs::remove_file(&tmp);
    }
    replaced
}
