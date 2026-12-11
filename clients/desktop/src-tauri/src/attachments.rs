//! Attachments and the browser rendition (ATT-01 to ATT-05, #0131).
//!
//! A received message's part and its HTML rendition are files the daemon
//! writes (`message.materialise_attachment`, `message.materialise_html`)
//! under its runtime directory, with a lifetime; this layer opens that file
//! with the system opener, as the TUI's `to` and `tb` do, and leaves the
//! handle unreleased, because the viewer just launched holds the file. A save
//! copies each part into a directory the user names, with the `_1` rule for a
//! name already taken, then releases the handle; an export does the same with
//! the message itself, its `.eml` (`message.materialise_eml`, `mp mail export`,
//! PERSO-174).
//!
//! A draft's attachments are the paths its `attachments:` frontmatter lists.
//! The daemon reads, appends and removes them (`draft.attachments`,
//! `draft.attach`, `draft.detach`, #0131), with the TUI prompt's checks. An
//! entry is stored as typed (`~` kept), and resolves the way the send path
//! resolves it: `~` against the home directory, a relative entry against the
//! draft file's own directory (ATT-03).
//!
//! Every received-message command takes a [`MessageSource`]: a stored row, or
//! a server-only search hit addressed as `message_fetch` addresses it, whose
//! parts, view and `.eml` the daemon reads from the server's copy without
//! ingesting it (PERSO-155), as the TUI's search overlay asks for them. A
//! hit's markup is in the hit, and is written with the charset and CSP tags
//! the TUI adds into this app's cache directory before the browser opens it. A draft's send
//! rendition (`draft.html`, PERSO-136) is inline in the answer too, and goes
//! the same way, one directory per draft id.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use mp_protocol::attachment::{MessageAttachment, MessageAttachments, METHOD_MESSAGE_ATTACHMENTS};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tauri::{AppHandle, Manager, State};

use crate::commands::{call, with_door, STUB_OPENER_ENV};
use crate::error::{refusal_sentence, Addressing, GuiError};
use crate::session::{Door, SessionHandle};

/// One materialisation: a store read and a file write in the daemon.
const HANDLE_BUDGET: Duration = Duration::from_secs(20);
/// A message's `.eml`, which for a row stored without its raw message (every
/// Graph row) is a round trip to the server first.
pub(crate) const EML_BUDGET: Duration = Duration::from_secs(90);
const RELEASE_BUDGET: Duration = Duration::from_secs(5);
/// A draft's attachment list read or rewritten by the daemon.
const DRAFT_BUDGET: Duration = Duration::from_secs(10);

/// The directory the Save dialog offers first.
pub const DEFAULT_SAVE_DIR: &str = "~/Downloads";

/// The cache subdirectory a server-only hit's rendition is written under.
pub(crate) const RENDITIONS: &str = "renditions";

/// A rendition older than this is swept at the next write.
const RENDITION_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

// ---------------------------------------------------------------------------
// Result shapes
// ---------------------------------------------------------------------------

/// The received message a command acts on: a stored row, or a server-search
/// hit the store holds no row for, by its `Message-ID` and the sidebar label
/// it was found under, the address `message.fetch` takes (PERSO-155).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MessageSource {
    Row { row_id: i64 },
    Hit { mailbox: String, message_id: String },
}

impl MessageSource {
    /// The address keys of a `message.*` call, `row_id` or `hit`, beside
    /// `account`.
    pub(crate) fn address(&self, account: &str) -> Value {
        let mut params = json!({"account": account});
        match self {
            MessageSource::Row { row_id } => params["row_id"] = json!(row_id),
            MessageSource::Hit {
                mailbox,
                message_id,
            } => params["hit"] = json!({"message_id": message_id, "mailbox": mailbox}),
        }
        params
    }

    /// A draft's `source` object for the same message.
    pub(crate) fn draft_source(&self) -> Value {
        match self {
            MessageSource::Row { row_id } => json!({"row_id": row_id}),
            MessageSource::Hit {
                mailbox,
                message_id,
            } => json!({"hit": {"message_id": message_id, "mailbox": mailbox}}),
        }
    }

    /// How long a materialisation may take: a row is a store read, a hit a
    /// download of the server's copy first.
    pub(crate) fn budget(&self) -> Duration {
        match self {
            MessageSource::Row { .. } => HANDLE_BUDGET,
            MessageSource::Hit { .. } => EML_BUDGET,
        }
    }
}

/// A file handed to the system opener.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct OpenedFile {
    pub name: String,
    pub path: String,
}

/// One part written into the save directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct SavedFile {
    pub part: u32,
    /// The part's name as the message carries it.
    pub name: String,
    /// Where it landed, `_1` and all.
    pub path: String,
}

/// One part that was not saved, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct SaveFailure {
    pub part: u32,
    pub error: GuiError,
}

/// The `.eml` `message_export` wrote.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct ExportedMessage {
    /// `<date>_<subject>.eml`, as the daemon named it.
    pub name: String,
    /// Where it landed, `_1` and all.
    pub path: String,
}

/// What `attachment_save` came to, one part at a time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct SavedAttachments {
    /// The directory, resolved to an absolute path.
    pub dir: String,
    pub saved: Vec<SavedFile>,
    pub failed: Vec<SaveFailure>,
}

/// One entry of a draft's `attachments:` list, as the daemon's
/// `mp_protocol::draft::DraftAttachment` answers it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct DraftAttachment {
    /// Zero-based, the list's order.
    pub index: u32,
    /// As the file spells it.
    pub entry: String,
    /// Where the send path finds it.
    pub path: String,
    /// Whether a file or a folder is there now; a send fails on a missing one.
    pub exists: bool,
    /// Whether `path` is a folder, whose regular files the send attaches.
    #[serde(default)]
    pub folder: bool,
    /// What the send attaches for the entry, as the daemon expanded it: the
    /// file itself or a folder's files; none when nothing is there to send.
    #[serde(default)]
    pub files: Vec<String>,
}

/// A draft's attachments, from its file: `mp_protocol::draft::DraftAttachments`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export_to = "gui/"))]
pub struct DraftAttachments {
    pub account: String,
    pub id: String,
    /// The draft file.
    pub path: String,
    pub attachments: Vec<DraftAttachment>,
}

/// A materialiser's answer, the fields this layer reads.
#[derive(Deserialize)]
pub(crate) struct Handle {
    pub(crate) handle: String,
    pub(crate) path: String,
    pub(crate) name: String,
}

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// A file name that names one file in one directory: not empty, not `.` or
/// `..`, and without a path separator or a NUL.
pub fn safe_file_name(name: &str) -> Result<&str, GuiError> {
    let bad = name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0']);
    if bad {
        return Err(GuiError::protocol(format!(
            "refusing the file name `{name}`: it is not one file in one directory"
        )));
    }
    Ok(name)
}

/// The save directory the user typed, as an absolute path. A relative one
/// is refused: the app has no working directory a user could mean.
pub fn resolve_dir(input: &str, home: Option<&Path>) -> Result<PathBuf, GuiError> {
    let typed = input.trim();
    if typed.is_empty() {
        return Err(GuiError::protocol("Name the directory to save into"));
    }
    let dir = mp_core::draft::expand_home(typed, home);
    if !dir.is_absolute() {
        return Err(GuiError::protocol(format!(
            "`{typed}` is not an absolute path; start it with / or ~"
        )));
    }
    if dir.exists() && !dir.is_dir() {
        return Err(GuiError::protocol(format!("`{typed}` is not a directory")));
    }
    Ok(dir)
}

// ---------------------------------------------------------------------------
// The opener
// ---------------------------------------------------------------------------

/// Hand `path` to the system opener (`open` on macOS, `xdg-open` elsewhere,
/// `mp_core::parse::open_file_with_system`, the TUI's). A fixture door
/// journals it instead, and `MP_DESKTOP_STUB_OPENER=1` logs it.
fn open_file(door: &Door, path: &Path) -> Result<(), GuiError> {
    if let Door::Fixture(fixture) = door {
        tracing::info!("[open] fixture: would open {}", path.display());
        fixture.record_open(&path.display().to_string());
        return Ok(());
    }
    if std::env::var_os(STUB_OPENER_ENV).is_some_and(|v| !v.is_empty() && v != "0") {
        tracing::info!("[open] stubbed: {}", path.display());
        return Ok(());
    }
    tracing::info!("[open] {}", path.display());
    mp_core::parse::open_file_with_system(path)
        .map_err(|e| GuiError::internal(format!("could not open {}: {e:#}", path.display())))
}

fn opened(path: &Path) -> OpenedFile {
    OpenedFile {
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        path: path.display().to_string(),
    }
}

// ---------------------------------------------------------------------------
// Received messages
// ---------------------------------------------------------------------------

/// One materialisation, its file checked to be the one file it names; the
/// Markdown rendition (`daemon_files.rs`) is one too.
pub(crate) fn materialise(door: &Door, method: &str, params: Value) -> Result<Handle, GuiError> {
    materialise_within(door, method, params, HANDLE_BUDGET)
}

/// [`materialise`] with its own budget.
pub(crate) fn materialise_within(
    door: &Door,
    method: &str,
    params: Value,
    budget: Duration,
) -> Result<Handle, GuiError> {
    let answer = call(door, method, params, budget, Addressing::Resource)?;
    let handle: Handle = crate::commands::decode(method, answer)?;
    safe_file_name(&handle.name)?;
    let file = Path::new(&handle.path);
    if !file.is_absolute() || file.file_name().is_none_or(|n| n != handle.name.as_str()) {
        return Err(GuiError::protocol(format!(
            "{method} answered a path `{}` that is not its file `{}`",
            handle.path, handle.name
        )));
    }
    Ok(handle)
}

/// Release a handle; a failure is a log line, since it expires anyway.
fn release(door: &Door, handle: &str) {
    if let Err(e) = call(
        door,
        "message.release_handle",
        json!({"handle": handle}),
        RELEASE_BUDGET,
        Addressing::Resource,
    ) {
        tracing::warn!("[attachments] releasing handle {handle}: {e}");
    }
}

/// The parts of `source` through `message.attachments`, the call `mp attachment open`,
/// `mp attachment save` and the TUI make (PERSO-222): in reading order, each with the
/// `part` that addresses it, and for a server-only hit the server copy's
/// parts (PERSO-155).
pub fn message_attachments_on(
    door: &Door,
    account: &str,
    source: &MessageSource,
) -> Result<Vec<MessageAttachment>, GuiError> {
    let answer = call(
        door,
        METHOD_MESSAGE_ATTACHMENTS,
        source.address(account),
        source.budget(),
        Addressing::Resource,
    )?;
    serde_json::from_value::<MessageAttachments>(answer)
        .map(|listing| listing.attachments)
        .map_err(|e| GuiError::protocol(format!("message.attachments did not decode: {e}")))
}

/// The `message.materialise_attachment` parameters of part `part`.
fn part_params(account: &str, source: &MessageSource, part: u32) -> Value {
    let mut params = source.address(account);
    params["part"] = json!(part);
    params
}

/// Open part `part` of `source` (ATT-01, the TUI's `to`). The handle stays
/// live for its lifetime, since the viewer holds the file.
pub fn attachment_open_on(
    door: &Door,
    account: &str,
    source: &MessageSource,
    part: u32,
) -> Result<OpenedFile, GuiError> {
    let handle = materialise_within(
        door,
        "message.materialise_attachment",
        part_params(account, source, part),
        source.budget(),
    )?;
    let path = PathBuf::from(&handle.path);
    open_file(door, &path)?;
    Ok(opened(&path))
}

/// Save `parts` of `source` into `dest_dir` (ATT-02, the TUI's `ts`), in the
/// order given. Two parts under one name, or a name the
/// directory already has, become `name_1.ext` and on; each handle is
/// released once its file is copied. A part that fails is in `failed` and
/// the rest go ahead.
pub fn attachment_save_on(
    door: &Door,
    account: &str,
    source: &MessageSource,
    parts: &[u32],
    dest_dir: &str,
    home: Option<&Path>,
) -> Result<SavedAttachments, GuiError> {
    if parts.is_empty() {
        return Err(GuiError::protocol("Pick at least one attachment to save"));
    }
    let dir = resolve_dir(dest_dir, home)?;
    let mut saved = Vec::new();
    let mut failed = Vec::new();
    for &part in parts {
        let handle = match materialise_within(
            door,
            "message.materialise_attachment",
            part_params(account, source, part),
            source.budget(),
        ) {
            Ok(handle) => handle,
            Err(error) => {
                failed.push(SaveFailure { part, error });
                continue;
            }
        };
        let copied = mp_core::parse::save_attachment(Path::new(&handle.path), &dir);
        release(door, &handle.handle);
        match copied {
            Ok(path) => saved.push(SavedFile {
                part,
                name: handle.name,
                path: path.display().to_string(),
            }),
            Err(e) => failed.push(SaveFailure {
                part,
                error: GuiError::internal(format!(
                    "could not write {} into {}: {e:#}",
                    handle.name,
                    dir.display()
                )),
            }),
        }
    }
    Ok(SavedAttachments {
        dir: dir.display().to_string(),
        saved,
        failed,
    })
}

/// Export `source` into `dest_dir` as its RFC 822 file, `<date>_<subject>.eml`
/// (the TUI's `te`, `mp mail export`, PERSO-174): the daemon materialises it, from
/// the server's raw copy for a server-only hit, which it ingests nothing for;
/// the copy takes the `_1` rule of a save, and the handle is released once
/// copied.
pub fn message_export_on(
    door: &Door,
    account: &str,
    source: &MessageSource,
    dest_dir: &str,
    home: Option<&Path>,
) -> Result<ExportedMessage, GuiError> {
    let dir = resolve_dir(dest_dir, home)?;
    let handle = materialise_within(
        door,
        "message.materialise_eml",
        source.address(account),
        EML_BUDGET,
    )?;
    let copied = mp_core::parse::save_attachment(Path::new(&handle.path), &dir);
    release(door, &handle.handle);
    let path = copied.map_err(|e| {
        GuiError::internal(format!(
            "could not write {} into {}: {e:#}",
            handle.name,
            dir.display()
        ))
    })?;
    Ok(ExportedMessage {
        name: handle.name,
        path: path.display().to_string(),
    })
}

/// Open the browser rendition of the stored message `row_id` (ATT-05, the
/// TUI's `tb`): the daemon writes it with the charset, the CSP tag and the
/// `cid:` images inlined. `None` is a message with no HTML part (the
/// daemon's `-32602`), which the TUI reports as "No HTML version available".
pub fn html_open_on(
    door: &Door,
    account: &str,
    row_id: i64,
) -> Result<Option<OpenedFile>, GuiError> {
    let handle = match materialise(
        door,
        "message.materialise_html",
        json!({"account": account, "row_id": row_id}),
    ) {
        Ok(handle) => handle,
        Err(GuiError::NotFound {
            code: Some(-32602), ..
        }) => return Ok(None),
        Err(e) => return Err(e),
    };
    let path = PathBuf::from(&handle.path);
    open_file(door, &path)?;
    Ok(Some(opened(&path)))
}

/// Where a server-only hit's rendition goes: one directory per markup, so
/// the same hit opened twice rewrites one file.
pub fn rendition_path(cache_dir: &Path, html: &str) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    html.hash(&mut hasher);
    cache_dir
        .join(RENDITIONS)
        .join(format!("hit-{:016x}", hasher.finish()))
        .join("message.html")
}

/// Remove the renditions older than [`RENDITION_MAX_AGE`].
fn sweep_renditions(cache_dir: &Path, now: SystemTime) {
    let Ok(entries) = fs::read_dir(cache_dir.join(RENDITIONS)) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age > RENDITION_MAX_AGE);
        if old {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// Open a server-only hit's markup in the browser (the TUI's search `b` on
/// an unresolved hit): the charset and CSP tags added, as the TUI's
/// `html_temp_file` does, written under `cache_dir`. The tag's policy
/// follows `[reader] remote_images` as the daemon loaded it
/// ([`crate::reader::remote_images`]).
pub fn hit_html_open_on(door: &Door, cache_dir: &Path, html: &str) -> Result<OpenedFile, GuiError> {
    sweep_renditions(cache_dir, SystemTime::now());
    let path = rendition_path(cache_dir, html);
    let page = mp_core::parse::inject_csp_meta(
        &mp_core::parse::ensure_utf8_charset(html),
        crate::reader::remote_images(door),
    );
    write_private(cache_dir, &path, page.as_bytes())?;
    open_file(door, &path)?;
    Ok(opened(&path))
}

/// Where a draft's send rendition goes: `renditions/draft-<id>/message.html`,
/// the id kept to ASCII letters, digits, `-` and `_` (anything else `_`),
/// since a hand-written `id:` is any string and this one names a directory,
/// the TUI's `html_rendition_for_draft` stem. A second `tb` on the same draft
/// rewrites the one file.
pub fn draft_rendition_path(cache_dir: &Path, id: &str) -> PathBuf {
    let stem: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    cache_dir
        .join(RENDITIONS)
        .join(format!("draft-{stem}"))
        .join("message.html")
}

/// Open the draft `id` in the browser as its send would build it (ATT-05 on a
/// draft, the TUI's `tb` on a Drafts row): `draft.html` answers the HTML part
/// with the signature the body carries and the quoted original, already
/// hardened; the charset and CSP tags go on again, as for a hit, since they
/// are idempotent and the browser has no header to lean on, the CSP tag under
/// the policy the answer names ([`crate::reader::applied_remote_images`]),
/// the one the daemon wrote the rendition under (PERSO-386).
pub fn draft_html_open_on(
    door: &Door,
    cache_dir: &Path,
    account: &str,
    id: &str,
) -> Result<OpenedFile, GuiError> {
    let answer = call(
        door,
        "draft.html",
        json!({"account": account, "id": id}),
        HANDLE_BUDGET,
        Addressing::Resource,
    )?;
    let html = answer["html"]
        .as_str()
        .ok_or_else(|| GuiError::protocol("draft.html answered no `html`"))?;
    sweep_renditions(cache_dir, SystemTime::now());
    let path = draft_rendition_path(cache_dir, id);
    let page = mp_core::parse::inject_csp_meta(
        &mp_core::parse::ensure_utf8_charset(html),
        crate::reader::applied_remote_images(&answer),
    );
    write_private(cache_dir, &path, page.as_bytes())?;
    open_file(door, &path)?;
    Ok(opened(&path))
}

/// Write a rendition readable by its owner only, as the daemon's handles and
/// the TUI's temp files are: `renditions/` and the `hit-*` directory 0700
/// (tightened if they exist wider), the file 0600.
pub(crate) fn write_private(cache_dir: &Path, path: &Path, bytes: &[u8]) -> Result<(), GuiError> {
    let private_dir = |dir: &Path| {
        mp_core::config::create_private_dir_all(dir)
            .map_err(|e| GuiError::internal(format!("could not create {}: {e}", dir.display())))
    };
    private_dir(&cache_dir.join(RENDITIONS))?;
    if let Some(dir) = path.parent() {
        private_dir(dir)?;
    }
    let failed =
        |e: std::io::Error| GuiError::internal(format!("could not write {}: {e}", path.display()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        options.mode(0o600);
        let mut file = options.open(path).map_err(failed)?;
        // `mode` applies to a new file only; one the same hit wrote before
        // is narrowed too.
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(failed)?;
        std::io::Write::write_all(&mut file, bytes).map_err(failed)
    }
    #[cfg(not(unix))]
    {
        let mut file = options.open(path).map_err(failed)?;
        std::io::Write::write_all(&mut file, bytes).map_err(failed)
    }
}

// ---------------------------------------------------------------------------
// A draft's attachments
// ---------------------------------------------------------------------------

/// The daemon's answer to a `draft.attach*` call, under this layer's type.
fn draft_call(
    door: &Door,
    method: &str,
    params: Value,
    how: Addressing,
) -> Result<DraftAttachments, GuiError> {
    let answer = door
        .call_within(method, params, DRAFT_BUDGET)
        .map_err(|e| {
            let error = GuiError::from_call(&e, how);
            // The dialog shows the daemon's own sentence, the one the TUI's
            // prompt says, without the refusal's frame and code.
            match (&error, refusal_sentence(&format!("{e:#}"))) {
                (GuiError::Protocol { code, .. }, Some(sentence)) => GuiError::Protocol {
                    message: sentence.to_string(),
                    code: *code,
                },
                (GuiError::NotFound { code, .. }, Some(sentence)) => GuiError::NotFound {
                    message: sentence.to_string(),
                    code: *code,
                },
                _ => error,
            }
        })?;
    serde_json::from_value(answer)
        .map_err(|e| GuiError::protocol(format!("{method} did not decode: {e}")))
}

/// The attachments the draft `id` lists, resolved: `draft.attachments`.
pub fn draft_attachments_on(
    door: &Door,
    account: &str,
    id: &str,
) -> Result<DraftAttachments, GuiError> {
    draft_call(
        door,
        "draft.attachments",
        json!({"account": account, "id": id}),
        Addressing::Resource,
    )
}

/// Append `input` to the draft's `attachments:` list (ATT-03, the TUI's
/// `ta`): `draft.attach`, which refuses what the TUI's prompt refuses (a
/// relative path, a directory, a missing file, one already attached) and
/// stores the entry as typed, so a `~` path stays portable.
pub fn draft_attach_on(
    door: &Door,
    account: &str,
    id: &str,
    input: &str,
) -> Result<DraftAttachments, GuiError> {
    let typed = input.trim();
    if typed.is_empty() {
        return Err(GuiError::protocol("Type the path of the file to attach"));
    }
    draft_call(
        door,
        "draft.attach",
        json!({"account": account, "id": id, "path": typed}),
        Addressing::Params,
    )
}

/// Remove entry `index` from the draft's `attachments:` list:
/// `draft.detach`; the file it named is not touched.
pub fn draft_attachment_remove_on(
    door: &Door,
    account: &str,
    id: &str,
    index: u32,
) -> Result<DraftAttachments, GuiError> {
    draft_call(
        door,
        "draft.detach",
        json!({"account": account, "id": id, "index": index}),
        Addressing::Params,
    )
}

/// Open entry `index` of the draft's list with the system opener (ATT-04):
/// the very file a send would attach, where the daemon resolved it. For a
/// folder entry, `file` is the position of one of the files the daemon lists
/// inside it (PERSO-215), the files the TUI's `o` offers for the entry.
pub fn draft_attachment_open_on(
    door: &Door,
    account: &str,
    id: &str,
    index: u32,
    file: Option<u32>,
) -> Result<OpenedFile, GuiError> {
    let listing = draft_attachments_on(door, account, id)?;
    let count = listing.attachments.len();
    let entry = listing
        .attachments
        .into_iter()
        .find(|a| a.index == index)
        .ok_or_else(|| {
            GuiError::not_found(format!(
                "the draft lists {count} attachments, no number {}",
                index + 1
            ))
        })?;
    let path = match (entry.folder, file) {
        (true, Some(n)) => PathBuf::from(entry.files.get(n as usize).ok_or_else(|| {
            GuiError::not_found(format!(
                "{} holds {} files to send, no number {}",
                entry.entry,
                entry.files.len(),
                n + 1
            ))
        })?),
        (true, None) => {
            return Err(GuiError::protocol(format!(
                "{} is a folder; open one of its files",
                entry.entry
            )))
        }
        (false, _) => PathBuf::from(&entry.path),
    };
    if !entry.exists || !path.is_file() {
        return Err(GuiError::not_found(format!(
            "{} is missing: no file at {}",
            entry.entry,
            path.display()
        )));
    }
    open_file(door, &path)?;
    Ok(opened(&path))
}

// ---------------------------------------------------------------------------
// The commands
// ---------------------------------------------------------------------------

/// The parts of a stored message or a server-only hit, `part`'s order.
#[tauri::command(rename_all = "snake_case")]
pub async fn message_attachments(
    session: State<'_, SessionHandle>,
    account: String,
    source: MessageSource,
) -> Result<Vec<MessageAttachment>, GuiError> {
    with_door(&session, move |_, door| {
        message_attachments_on(door, &account, &source)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn attachment_open(
    session: State<'_, SessionHandle>,
    account: String,
    source: MessageSource,
    part: u32,
) -> Result<OpenedFile, GuiError> {
    with_door(&session, move |_, door| {
        attachment_open_on(door, &account, &source, part)
    })
    .await
}

/// `dest_dir` absolute or `~`-relative; the dialog offers [`DEFAULT_SAVE_DIR`].
#[tauri::command(rename_all = "snake_case")]
pub async fn attachment_save(
    session: State<'_, SessionHandle>,
    account: String,
    source: MessageSource,
    parts: Vec<u32>,
    dest_dir: String,
) -> Result<SavedAttachments, GuiError> {
    with_door(&session, move |_, door| {
        attachment_save_on(
            door,
            &account,
            &source,
            &parts,
            &dest_dir,
            home_dir().as_deref(),
        )
    })
    .await
}

/// `dest_dir` absolute or `~`-relative, as `attachment_save`'s.
#[tauri::command(rename_all = "snake_case")]
pub async fn message_export(
    session: State<'_, SessionHandle>,
    account: String,
    source: MessageSource,
    dest_dir: String,
) -> Result<ExportedMessage, GuiError> {
    with_door(&session, move |_, door| {
        message_export_on(door, &account, &source, &dest_dir, home_dir().as_deref())
    })
    .await
}

/// `null` when the message has no HTML part.
#[tauri::command(rename_all = "snake_case")]
pub async fn html_open(
    session: State<'_, SessionHandle>,
    account: String,
    row_id: i64,
) -> Result<Option<OpenedFile>, GuiError> {
    with_door(&session, move |_, door| {
        html_open_on(door, &account, row_id)
    })
    .await
}

/// The app's cache directory, or the fixture's own under its run directory.
pub(crate) fn cache_dir(app: &AppHandle, door: &Door) -> Result<PathBuf, GuiError> {
    match door {
        Door::Fixture(fixture) => Ok(fixture.root().join("cache")),
        Door::Daemon(_) => app
            .path()
            .app_cache_dir()
            .map_err(|e| GuiError::internal(format!("no app cache directory: {e}"))),
    }
}

#[tauri::command(rename_all = "snake_case")]
pub async fn hit_html_open(
    app: AppHandle,
    session: State<'_, SessionHandle>,
    html: String,
) -> Result<OpenedFile, GuiError> {
    with_door(&session, move |_, door| {
        let cache = cache_dir(&app, door)?;
        hit_html_open_on(door, &cache, &html)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn draft_html_open(
    app: AppHandle,
    session: State<'_, SessionHandle>,
    account: String,
    id: String,
) -> Result<OpenedFile, GuiError> {
    with_door(&session, move |_, door| {
        let cache = cache_dir(&app, door)?;
        draft_html_open_on(door, &cache, &account, &id)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn draft_attachments(
    session: State<'_, SessionHandle>,
    account: String,
    id: String,
) -> Result<DraftAttachments, GuiError> {
    with_door(&session, move |_, door| {
        draft_attachments_on(door, &account, &id)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn draft_attach(
    session: State<'_, SessionHandle>,
    account: String,
    id: String,
    path: String,
) -> Result<DraftAttachments, GuiError> {
    with_door(&session, move |_, door| {
        draft_attach_on(door, &account, &id, &path)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn draft_attachment_remove(
    session: State<'_, SessionHandle>,
    account: String,
    id: String,
    index: u32,
) -> Result<DraftAttachments, GuiError> {
    with_door(&session, move |_, door| {
        draft_attachment_remove_on(door, &account, &id, index)
    })
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn draft_attachment_open(
    session: State<'_, SessionHandle>,
    account: String,
    id: String,
    index: u32,
    file: Option<u32>,
) -> Result<OpenedFile, GuiError> {
    with_door(&session, move |_, door| {
        draft_attachment_open_on(door, &account, &id, index, file)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::Fixture;
    use std::sync::Arc;

    /// A fixture door and the fixture behind it, its events dropped.
    fn fixture_door() -> (Door, Arc<Fixture>) {
        let (tx, rx) = std::sync::mpsc::channel();
        std::mem::forget(rx);
        let fixture = Arc::new(Fixture::load(tx).expect("fixture"));
        (Door::Fixture(Arc::clone(&fixture)), fixture)
    }

    /// A fresh directory for one test.
    fn scratch(purpose: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "mp-desktop-att-{purpose}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn calls_of(fixture: &Fixture, method: &str) -> Vec<Value> {
        fixture
            .calls()
            .into_iter()
            .filter(|(m, _)| m == method)
            .map(|(_, p)| p)
            .collect()
    }

    #[test]
    fn a_file_name_with_a_separator_or_a_dot_name_is_refused() {
        for bad in ["", ".", "..", "a/b.pdf", "..\\x.pdf", "/etc/passwd", "a\0b"] {
            assert!(safe_file_name(bad).is_err(), "{bad:?} passed");
        }
        for good in ["ledger-q3.pdf", ".hidden", "a b (1).pdf", "Ümlaut.txt"] {
            assert_eq!(safe_file_name(good).unwrap(), good);
        }
    }

    #[test]
    fn the_save_directory_expands_home_and_refuses_a_relative_path_or_a_file() {
        let home = scratch("home");
        let file = home.join("plain.txt");
        fs::write(&file, "x").unwrap();
        assert_eq!(
            resolve_dir(DEFAULT_SAVE_DIR, Some(&home)).unwrap(),
            home.join("Downloads")
        );
        assert_eq!(resolve_dir(" ~ ", Some(&home)).unwrap(), home);
        assert_eq!(
            resolve_dir("/var/x", Some(&home)).unwrap(),
            PathBuf::from("/var/x")
        );
        assert!(resolve_dir("Downloads", Some(&home))
            .unwrap_err()
            .message()
            .contains("not an absolute path"));
        assert!(resolve_dir("~/Downloads", None).is_err());
        assert!(resolve_dir("  ", Some(&home)).is_err());
        assert!(resolve_dir("~/plain.txt", Some(&home))
            .unwrap_err()
            .message()
            .contains("not a directory"));
    }

    #[test]
    fn a_hit_rendition_lands_in_the_cache_directory_one_directory_per_markup() {
        let cache = Path::new("/cache/dev.mailypoppins.desktop");
        let a = rendition_path(cache, "<p>a</p>");
        assert!(a.starts_with(cache.join(RENDITIONS)));
        assert_eq!(a.file_name().unwrap(), "message.html");
        assert_eq!(a, rendition_path(cache, "<p>a</p>"));
        assert_ne!(a, rendition_path(cache, "<p>b</p>"));
    }

    #[test]
    fn a_sweep_removes_renditions_older_than_a_day_only() {
        let cache = scratch("sweep");
        let path = rendition_path(&cache, "<p>old</p>");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "x").unwrap();
        sweep_renditions(&cache, SystemTime::now());
        assert!(path.exists());
        sweep_renditions(&cache, SystemTime::now() + RENDITION_MAX_AGE * 2);
        assert!(!path.exists());
    }

    const ROW: MessageSource = MessageSource::Row { row_id: 1001 };

    fn server_only() -> MessageSource {
        MessageSource::Hit {
            mailbox: "Archive".to_string(),
            message_id: "<server-only@fixture.example>".to_string(),
        }
    }

    #[test]
    fn open_materialises_the_part_and_hands_the_daemons_file_to_the_opener() {
        let (door, fixture) = fixture_door();
        let file = attachment_open_on(&door, "work", &ROW, 0).unwrap();
        assert_eq!(file.name, "ledger-q3.pdf");
        assert!(Path::new(&file.path).is_file());
        assert!(Path::new(&file.path).starts_with(fixture.root().join("handles")));
        assert_eq!(fixture.opened(), vec![file.path.clone()]);
        // The viewer holds the file: no release.
        assert!(calls_of(&fixture, "message.release_handle").is_empty());
        let missing = attachment_open_on(&door, "work", &ROW, 3).unwrap_err();
        assert!(matches!(missing, GuiError::NotFound { .. }), "{missing:?}");
        assert_eq!(fixture.opened().len(), 1);
    }

    #[test]
    fn save_applies_the_underscore_rule_and_releases_each_handle() {
        let (door, fixture) = fixture_door();
        let home = scratch("save");
        let first = attachment_save_on(&door, "work", &ROW, &[0], "~/out", Some(&home)).unwrap();
        assert_eq!(first.dir, home.join("out").display().to_string());
        assert_eq!(first.saved.len(), 1);
        assert_eq!(
            first.saved[0].path,
            home.join("out/ledger-q3.pdf").display().to_string()
        );
        let again = attachment_save_on(&door, "work", &ROW, &[0, 4], "~/out", Some(&home)).unwrap();
        assert_eq!(
            again.saved[0].path,
            home.join("out/ledger-q3_1.pdf").display().to_string()
        );
        assert_eq!(again.failed.len(), 1);
        assert_eq!(again.failed[0].part, 4);
        assert_eq!(calls_of(&fixture, "message.release_handle").len(), 2);
        assert!(fixture.opened().is_empty());
        assert!(attachment_save_on(&door, "work", &ROW, &[], "~/out", Some(&home)).is_err());
        assert!(attachment_save_on(&door, "work", &ROW, &[0], "out", Some(&home)).is_err());
    }

    /// `te` (PERSO-174): the daemon's `.eml`, named by the export rule,
    /// copied with the `_1` rule, its handle released; a relative directory
    /// or a row the store does not hold writes nothing.
    #[test]
    fn export_copies_the_messages_eml_and_releases_its_handle() {
        let (door, fixture) = fixture_door();
        let home = scratch("export");
        let first = message_export_on(&door, "work", &ROW, "~/out", Some(&home)).unwrap();
        assert_eq!(first.name, "2026-09-29_Quarterly ledger review.eml");
        let path = home.join("out/2026-09-29_Quarterly ledger review.eml");
        assert_eq!(first.path, path.display().to_string());
        let eml = fs::read_to_string(&path).unwrap();
        assert!(
            eml.starts_with("From: Ivana Petrova <ivana@example.com>\r\n"),
            "{eml}"
        );
        assert!(eml.contains("\r\n\r\nHi,\r\n"), "{eml}");
        let again = message_export_on(&door, "work", &ROW, "~/out", Some(&home)).unwrap();
        assert_eq!(
            again.path,
            home.join("out/2026-09-29_Quarterly ledger review_1.eml")
                .display()
                .to_string()
        );
        assert_eq!(
            calls_of(&fixture, "message.materialise_eml"),
            vec![json!({"account": "work", "row_id": 1001}); 2]
        );
        assert_eq!(calls_of(&fixture, "message.release_handle").len(), 2);
        assert!(message_export_on(&door, "work", &ROW, "out", Some(&home)).is_err());
        let gone = message_export_on(
            &door,
            "work",
            &MessageSource::Row { row_id: 9999 },
            "~/out",
            Some(&home),
        )
        .unwrap_err();
        assert!(matches!(gone, GuiError::NotFound { .. }), "{gone:?}");
        assert!(fixture.opened().is_empty());
    }

    /// A server-only hit exports through `message.materialise_eml`'s `hit`
    /// address, named off the server's copy; a Message-ID the server does
    /// not have writes nothing (PERSO-174).
    #[test]
    fn a_server_only_hit_exports_through_its_message_id() {
        let (door, fixture) = fixture_door();
        let home = scratch("hit-export");
        let exported =
            message_export_on(&door, "work", &server_only(), "~/out", Some(&home)).unwrap();
        assert_eq!(exported.name, "2025-03-03_Server-only match.eml");
        let eml = fs::read_to_string(&exported.path).unwrap();
        assert!(
            eml.contains("Message-ID: <server-only@fixture.example>\r\n"),
            "{eml}"
        );
        assert_eq!(
            calls_of(&fixture, "message.materialise_eml"),
            vec![json!({
                "account": "work",
                "hit": {"message_id": "<server-only@fixture.example>", "mailbox": "Archive"},
            })]
        );
        assert_eq!(calls_of(&fixture, "message.release_handle").len(), 1);
        let nowhere = MessageSource::Hit {
            mailbox: "Archive".to_string(),
            message_id: "<nowhere@example.com>".to_string(),
        };
        assert!(message_export_on(&door, "work", &nowhere, "~/out", Some(&home)).is_err());
    }

    /// `to` and `ts` on a server-only hit list, open and save the server
    /// copy's parts through the same calls as a row's, with the hit's
    /// address, instead of asking for a fetch first (PERSO-155).
    #[test]
    fn a_server_only_hits_parts_are_listed_opened_and_saved() {
        let (door, fixture) = fixture_door();
        let parts = message_attachments_on(&door, "work", &server_only()).unwrap();
        assert_eq!(parts.len(), 1, "{parts:?}");
        assert_eq!(parts[0].name, "server-only-notes.txt");
        assert_eq!(parts[0].part, 0);
        let address = json!({"message_id": "<server-only@fixture.example>", "mailbox": "Archive"});
        assert_eq!(
            calls_of(&fixture, "message.attachments"),
            vec![json!({"account": "work", "hit": address})]
        );

        let opened = attachment_open_on(&door, "work", &server_only(), 0).unwrap();
        assert_eq!(opened.name, "server-only-notes.txt");
        assert_eq!(fixture.opened(), vec![opened.path.clone()]);

        let home = scratch("hit-save");
        let saved =
            attachment_save_on(&door, "work", &server_only(), &[0], "~/out", Some(&home)).unwrap();
        assert_eq!(
            saved.saved[0].path,
            home.join("out/server-only-notes.txt").display().to_string()
        );
        assert_eq!(
            calls_of(&fixture, "message.materialise_attachment"),
            vec![json!({"account": "work", "hit": address, "part": 0}); 2]
        );
    }

    #[test]
    fn html_opens_the_daemons_rendition_and_a_message_without_markup_is_none() {
        let (door, fixture) = fixture_door();
        let file = html_open_on(&door, "work", 1001)
            .unwrap()
            .expect("1001 has HTML");
        assert_eq!(file.name, "message.html");
        let page = fs::read_to_string(&file.path).unwrap();
        assert!(page.contains("Content-Security-Policy"), "{page}");
        assert_eq!(fixture.opened(), vec![file.path]);
        assert_eq!(html_open_on(&door, "work", 1002).unwrap(), None);
        assert_eq!(fixture.opened().len(), 1);
    }

    #[test]
    fn a_hit_rendition_carries_the_charset_and_the_csp_and_opens() {
        let (door, fixture) = fixture_door();
        let cache = scratch("cache");
        let file = hit_html_open_on(&door, &cache, "<html><body>Grüße</body></html>").unwrap();
        assert!(Path::new(&file.path).starts_with(cache.join(RENDITIONS)));
        let page = fs::read_to_string(&file.path).unwrap();
        assert!(page.contains("Content-Security-Policy"));
        assert!(page.to_lowercase().contains("charset=\"utf-8\""), "{page}");
        assert!(page.contains("Grüße"));
        assert_eq!(fixture.opened(), vec![file.path]);
    }

    #[test]
    fn a_browser_rendition_in_fixture_mode_carries_the_strict_policy() {
        // Fixture mode asks no daemon for the key (`reader::remote_images`), so a
        // hit's file and a draft's block remote images.
        let (door, _fixture) = fixture_door();
        let cache = scratch("strict-csp");
        let strict = format!("content=\"{}\"", mp_core::parse::csp_policy(false));
        let hit = hit_html_open_on(&door, &cache, "<img src=\"https://t.example/p.gif\">").unwrap();
        let draft = draft_html_open_on(&door, &cache, "work", "angebot-antwort").unwrap();
        for file in [hit, draft] {
            let page = fs::read_to_string(&file.path).unwrap();
            assert!(page.contains(&strict), "{page}");
            assert!(!page.contains("img-src data: https:"), "{page}");
        }
    }

    #[test]
    fn a_drafts_send_rendition_is_written_per_draft_and_opened() {
        let (door, fixture) = fixture_door();
        let cache = scratch("draft-html");
        let file = draft_html_open_on(&door, &cache, "work", "angebot-antwort").unwrap();
        assert_eq!(
            Path::new(&file.path),
            cache
                .join(RENDITIONS)
                .join("draft-angebot-antwort/message.html")
        );
        assert_eq!(file.name, "message.html");
        let page = fs::read_to_string(&file.path).unwrap();
        assert!(page.contains("vielen Dank für das Angebot"), "{page}");
        assert!(page.contains("Content-Security-Policy"), "{page}");
        assert_eq!(page.matches("Content-Security-Policy").count(), 1);
        assert!(page.to_lowercase().contains("charset=\"utf-8\""), "{page}");
        assert_eq!(fixture.opened(), vec![file.path.clone()]);
        assert_eq!(
            calls_of(&fixture, "draft.html"),
            vec![json!({"account": "work", "id": "angebot-antwort"})]
        );
        // A second open rewrites the one file.
        let again = draft_html_open_on(&door, &cache, "work", "angebot-antwort").unwrap();
        assert_eq!(again.path, file.path);
        // A draft that is gone opens nothing.
        let gone = draft_html_open_on(&door, &cache, "work", "nope").unwrap_err();
        assert!(matches!(gone, GuiError::NotFound { .. }), "{gone:?}");
        assert_eq!(fixture.opened().len(), 2);
    }

    #[test]
    fn a_draft_id_names_one_directory_under_the_renditions() {
        let cache = Path::new("/cache");
        for (id, dir) in [
            ("0123abcd", "draft-0123abcd"),
            ("../etc/x", "draft-___etc_x"),
            ("a b.ü", "draft-a_b__"),
        ] {
            let path = draft_rendition_path(cache, id);
            assert_eq!(
                path,
                cache.join(RENDITIONS).join(dir).join("message.html"),
                "{id}"
            );
        }
    }

    /// The rendition is the owner's only, like the daemon's handles: the
    /// directories 0700, the file 0600, and a wider leftover narrowed.
    #[cfg(unix)]
    #[test]
    fn a_hit_rendition_is_private_to_its_owner() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let (door, _fixture) = fixture_door();
        let cache = scratch("private");
        let html = "<p>private</p>";
        let path = rendition_path(&cache, html);
        let hit = path.parent().unwrap();
        fs::create_dir_all(hit).unwrap();
        fs::set_permissions(cache.join(RENDITIONS), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(hit, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(&path, "old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();

        let file = hit_html_open_on(&door, &cache, html).unwrap();
        assert_eq!(Path::new(&file.path), path);
        assert_eq!(mode(&cache.join(RENDITIONS)), 0o700);
        assert_eq!(mode(hit), 0o700);
        assert_eq!(mode(&path), 0o600);
        assert!(fs::read_to_string(&path).unwrap().contains("private"));

        let other = rendition_path(&cache, "<p>fresh</p>");
        hit_html_open_on(&door, &cache, "<p>fresh</p>").unwrap();
        assert_eq!(mode(other.parent().unwrap()), 0o700);
        assert_eq!(mode(&other), 0o600);
    }

    #[test]
    fn attach_appends_in_order_refuses_duplicates_and_missing_files_and_remove_rewrites() {
        let (door, fixture) = fixture_door();
        let home = scratch("attach");
        fixture.set_home(&home);
        let (a, b) = (home.join("a.pdf"), home.join("b.pdf"));
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        let draft = crate::commands::draft_path_on(&door, "work", "angebot-antwort")
            .unwrap()
            .path;
        let body = |p: &str| {
            mp_core::draft::parse_email_draft(Path::new(p))
                .unwrap()
                .body_markdown
        };
        let before = body(&draft);

        let one =
            draft_attach_on(&door, "work", "angebot-antwort", &a.display().to_string()).unwrap();
        assert_eq!(one.attachments.len(), 1);
        let two = draft_attach_on(&door, "work", "angebot-antwort", " ~/b.pdf ").unwrap();
        let entries: Vec<&str> = two.attachments.iter().map(|x| x.entry.as_str()).collect();
        assert_eq!(entries, [a.display().to_string().as_str(), "~/b.pdf"]);
        assert_eq!(two.attachments[1].path, b.display().to_string());
        assert!(two.attachments.iter().all(|x| x.exists));
        assert_eq!(body(&draft), before);
        let (method, params) = fixture.calls().last().cloned().expect("call");
        assert_eq!(method, "draft.attach", "the daemon writes the file");
        assert_eq!(params["path"], "~/b.pdf", "as typed, trimmed");

        let dup = draft_attach_on(&door, "work", "angebot-antwort", "~/a.pdf").unwrap_err();
        assert_eq!(
            dup.message(),
            format!("{} is already attached", a.display()),
            "the entry the list already has, without the refusal's frame"
        );
        let gone = draft_attach_on(&door, "work", "angebot-antwort", "~/nope.pdf").unwrap_err();
        assert_eq!(gone.message(), "No such file: ~/nope.pdf");
        assert!(draft_attach_on(&door, "work", "angebot-antwort", "a.pdf").is_err());
        assert!(draft_attach_on(&door, "work", "angebot-antwort", "~")
            .unwrap_err()
            .message()
            .contains("is a directory"));
        assert_eq!(
            draft_attach_on(&door, "work", "angebot-antwort", "  ")
                .unwrap_err()
                .message(),
            "Type the path of the file to attach"
        );

        let opened = draft_attachment_open_on(&door, "work", "angebot-antwort", 1, None).unwrap();
        assert_eq!(fixture.opened(), vec![b.display().to_string()]);
        assert_eq!(opened.name, "b.pdf");

        let left = draft_attachment_remove_on(&door, "work", "angebot-antwort", 0).unwrap();
        let entries: Vec<&str> = left.attachments.iter().map(|x| x.entry.as_str()).collect();
        assert_eq!(entries, ["~/b.pdf"]);
        assert!(a.exists(), "a remove leaves the file alone");
        assert_eq!(body(&draft), before);
        assert!(draft_attachment_remove_on(&door, "work", "angebot-antwort", 5).is_err());
        assert!(draft_attachment_open_on(&door, "work", "angebot-antwort", 5, None).is_err());

        fs::remove_file(&b).unwrap();
        let listed = draft_attachments_on(&door, "work", "angebot-antwort").unwrap();
        assert!(!listed.attachments[0].exists);
        let missing =
            draft_attachment_open_on(&door, "work", "angebot-antwort", 0, None).unwrap_err();
        assert!(missing.message().contains("is missing"));
    }

    /// A folder entry is listed as a folder with the files its send
    /// attaches, as the daemon answers it, and opens one of them by its
    /// position, the files the TUI's `o` offers (PERSO-215).
    #[test]
    fn a_folder_entry_lists_and_opens_the_files_its_send_attaches() {
        let (door, fixture) = fixture_door();
        let draft = crate::commands::draft_path_on(&door, "work", "angebot-antwort")
            .unwrap()
            .path;
        let dir = Path::new(&draft).parent().unwrap().to_path_buf();
        let folder = dir.join("perso-215-anlagen");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("b.txt"), "b").unwrap();
        fs::write(folder.join("a.txt"), "a").unwrap();
        fs::write(folder.join(".hidden"), "h").unwrap();
        let text = fs::read_to_string(&draft).unwrap();
        // The skeleton carries a bare `attachments:` key; a second one would
        // be a duplicate key, which no YAML parser reads as a frontmatter.
        assert!(text.contains("\nattachments:\n---\n"), "{text}");
        let text = text.replacen(
            "\nattachments:\n---\n",
            "\nattachments:\n  - perso-215-anlagen\n---\n",
            1,
        );
        fs::write(&draft, text).unwrap();

        let listed = draft_attachments_on(&door, "work", "angebot-antwort").unwrap();
        let entry = &listed.attachments[0];
        assert!(entry.exists && entry.folder, "{entry:?}");
        let (a, b) = (folder.join("a.txt"), folder.join("b.txt"));
        assert_eq!(
            entry.files,
            [a.display().to_string(), b.display().to_string()]
        );

        let opened =
            draft_attachment_open_on(&door, "work", "angebot-antwort", 0, Some(1)).unwrap();
        assert_eq!(opened.name, "b.txt");
        assert_eq!(fixture.opened(), vec![b.display().to_string()]);
        let whole =
            draft_attachment_open_on(&door, "work", "angebot-antwort", 0, None).unwrap_err();
        assert!(whole.message().contains("is a folder"), "{whole:?}");
        assert!(draft_attachment_open_on(&door, "work", "angebot-antwort", 0, Some(2)).is_err());
    }
}
