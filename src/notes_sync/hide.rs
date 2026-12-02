//! The notes folder hidden on an Exchange account read over IMAP, such as
//! TUM's (PERSO-373).
//!
//! IMAP has no hidden flag, so the folder IMAP created is hidden through
//! Exchange Web Services, on an account with an `[accounts.ews]` table: its
//! `PR_ATTR_HIDDEN` (`0x10F4`) set true keeps it out of Outlook and OWA.
//! The pass finds the folder by its name under the mailbox root, and sets the
//! flag when it is not set yet. The daemon asks once per run and account
//! after the flag is set, and at most once an hour while it is not.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use log::{info, warn};

use crate::calendar_backend::ews::fetch::{EwsFetch, EwsSession};
use crate::calendar_backend::ews::http::EwsHttp;
use crate::calendar_backend::ews::parse;
use crate::calendar_backend::xml;
use crate::config::{AccountConfig, EwsLogin};

/// `PR_ATTR_HIDDEN`, as a FindFolder asks for it and an UpdateFolder sets it.
const HIDDEN: &str = "<t:ExtendedFieldURI PropertyTag=\"0x10F4\" PropertyType=\"Boolean\"/>";

/// How long a failed hide waits before the next pass tries again.
const RETRY: Duration = Duration::from_secs(60 * 60);

/// What [`hide`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hidden {
    /// The folder was visible, and is hidden now.
    Now,
    /// The folder was hidden already.
    Already,
    /// The mailbox root holds no notes folder.
    Missing,
}

/// Hide the notes folder of the mailbox `session` reaches: FindFolder of
/// [`super::FOLDER`] under `msgfolderroot`, then an UpdateFolder of the
/// version it named when its `PR_ATTR_HIDDEN` is not true.
pub async fn hide<F: EwsFetch>(session: &EwsSession<F>) -> Result<Hidden> {
    let find = format!(
        "<m:FindFolder Traversal=\"Shallow\"><m:FolderShape><t:BaseShape>IdOnly</t:BaseShape>\
         <t:AdditionalProperties><t:FieldURI FieldURI=\"folder:DisplayName\"/>{HIDDEN}\
         </t:AdditionalProperties></m:FolderShape><m:Restriction><t:IsEqualTo>\
         <t:FieldURI FieldURI=\"folder:DisplayName\"/><t:FieldURIOrConstant>\
         <t:Constant Value=\"{}\"/></t:FieldURIOrConstant></t:IsEqualTo></m:Restriction>\
         <m:ParentFolderIds><t:DistinguishedFolderId Id=\"msgfolderroot\"/></m:ParentFolderIds>\
         </m:FindFolder>",
        xml::escape(super::FOLDER)
    );
    let answer = session.call(&find).await?;
    let message = parse::only_message(&answer, "FindFolder")
        .map_err(|e| anyhow!(e.sentence("FindFolder")))?;
    let folder = message
        .at(&["RootFolder", "Folders"])
        .into_iter()
        .flat_map(|folders| &folders.children)
        .find(|folder| folder.text_of("DisplayName") == Some(super::FOLDER));
    let Some(folder) = folder else {
        return Ok(Hidden::Missing);
    };
    let hidden = folder
        .children_named("ExtendedProperty")
        .any(|property| property.flag("Value") == Some(true));
    if hidden {
        return Ok(Hidden::Already);
    }
    let id = folder
        .child("FolderId")
        .ok_or_else(|| anyhow!("FindFolder named the notes folder without its FolderId"))?;
    let change_key = id
        .attr("ChangeKey")
        .map(|key| format!(" ChangeKey=\"{}\"", xml::escape(key)))
        .unwrap_or_default();
    let update = format!(
        "<m:UpdateFolder><m:FolderChanges><t:FolderChange>\
         <t:FolderId Id=\"{}\"{change_key}/><t:Updates><t:SetFolderField>{HIDDEN}\
         <t:Folder><t:ExtendedProperty>{HIDDEN}<t:Value>true</t:Value></t:ExtendedProperty>\
         </t:Folder></t:SetFolderField></t:Updates></t:FolderChange></m:FolderChanges>\
         </m:UpdateFolder>",
        xml::escape(id.attr("Id").unwrap_or_default())
    );
    let answer = session.call(&update).await?;
    parse::only_message(&answer, "UpdateFolder")
        .map_err(|e| anyhow!(e.sentence("UpdateFolder")))?;
    Ok(Hidden::Now)
}

/// The accounts a pass asked about: `None` once their folder is hidden,
/// else when the last attempt failed.
static ASKED: Mutex<Option<HashMap<String, Option<Instant>>>> = Mutex::new(None);

/// Hide `account`'s notes folder when it has an `[accounts.ews]` table and
/// this run has not hidden it yet; a failure is logged, and tried again an
/// hour later.
pub async fn ensure(account: &AccountConfig) {
    if account.ews.is_none() {
        return;
    }
    let due = |asked: &mut Option<HashMap<String, Option<Instant>>>| match asked
        .get_or_insert_with(HashMap::new)
        .get(&account.name)
    {
        None => true,
        Some(None) => false,
        Some(Some(failed)) => failed.elapsed() >= RETRY,
    };
    if !due(&mut ASKED.lock().unwrap_or_else(|e| e.into_inner())) {
        return;
    }
    let outcome = over_ews(account).await;
    let settled = match outcome {
        Ok(Hidden::Now) => {
            info!(
                "[notes] {}: the notes folder is now hidden from Outlook",
                account.name
            );
            None
        }
        Ok(Hidden::Already) => None,
        Ok(Hidden::Missing) => Some(Instant::now()),
        Err(e) => {
            warn!(
                "[notes] {}: could not hide the notes folder from Outlook: {e:#}",
                account.name
            );
            Some(Instant::now())
        }
    };
    ASKED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(account.name.clone(), settled);
}

/// [`hide`] over `account`'s EWS login, with the password its
/// `password_from` names.
async fn over_ews(account: &AccountConfig) -> Result<Hidden> {
    let login = EwsLogin::of(account)?;
    let password = crate::config::get_secret(&login.password_from.secret_key(&account.name))
        .ok()
        .filter(|password| !password.is_empty())
        .ok_or_else(|| {
            anyhow!(
                "no {} password is stored for its EWS login",
                login.password_from.as_str()
            )
        })?;
    hide(&EwsSession::new(EwsHttp::new(
        &account.name,
        &login,
        password,
    )?))
    .await
}
