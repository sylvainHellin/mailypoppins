//! The notes folder of an Exchange account read over IMAP, such as TUM's,
//! reached through Exchange Web Services on an account with an
//! `[accounts.ews]` table (PERSO-373).
//!
//! The folder is hidden from Outlook and OWA by its `PR_ATTR_HIDDEN`
//! (`0x10F4`), and Exchange's IMAP does not see a hidden folder: LIST
//! leaves it out, SELECT answers that it does not exist, and CREATE answers
//! NO "Folder name is reserved". So on such an account the pass reads and
//! writes the folder over EWS alone: it finds the folder by its name under
//! the mailbox root, creates it hidden when there is none, and hides one an
//! earlier build created over IMAP and left visible, messages and all.

use anyhow::{anyhow, Result};
use base64::Engine;

use super::folder::{Entry, NotesFolder};
use crate::calendar_backend::ews::fetch::{EwsFetch, EwsSession};
use crate::calendar_backend::ews::http::EwsHttp;
use crate::calendar_backend::ews::parse::{self, AnswerError};
use crate::calendar_backend::xml::{self, Element};
use crate::config::{AccountConfig, EwsLogin};

/// `PR_ATTR_HIDDEN`, as a FindFolder asks for it and an UpdateFolder or a
/// CreateFolder sets it.
const HIDDEN: &str = "<t:ExtendedFieldURI PropertyTag=\"0x10F4\" PropertyType=\"Boolean\"/>";

/// The property set true, in a folder's fields.
const HIDDEN_TRUE: &str = "<t:ExtendedProperty><t:ExtendedFieldURI PropertyTag=\"0x10F4\" \
     PropertyType=\"Boolean\"/><t:Value>true</t:Value></t:ExtendedProperty>";

/// The items one FindItem asks for; the server may answer fewer.
const PAGE: usize = 100;

/// What an item gone since it was found answers.
const ITEM_NOT_FOUND: &str = "ErrorItemNotFound";

/// The folder over one EWS session; its `FolderId` once opened.
pub struct EwsNotesFolder<F> {
    session: EwsSession<F>,
    folder: Option<String>,
}

impl EwsNotesFolder<EwsHttp> {
    /// The folder over `account`'s EWS login, with the password its
    /// `password_from` names.
    pub fn of(account: &AccountConfig) -> Result<Self> {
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
        Ok(EwsNotesFolder::new(EwsSession::new(EwsHttp::new(
            &account.name,
            &login,
            password,
        )?)))
    }
}

impl<F: EwsFetch> EwsNotesFolder<F> {
    pub fn new(session: EwsSession<F>) -> Self {
        EwsNotesFolder {
            session,
            folder: None,
        }
    }

    /// The single response message of `operation` sent as `body`.
    async fn only(&self, operation: &str, body: &str) -> Result<Element> {
        let answer = self.session.call(body).await?;
        parse::only_message(&answer, operation).map_err(|e| anyhow!(e.sentence(operation)))
    }

    fn folder(&self) -> Result<String> {
        self.folder
            .clone()
            .ok_or_else(|| anyhow!("the notes folder was used before it was opened"))
    }

    /// The notes folder under the mailbox root as its `FolderId`, and
    /// whether its `PR_ATTR_HIDDEN` is true; `None` when there is none.
    async fn find(&self) -> Result<Option<(Element, bool)>> {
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
        let message = self.only("FindFolder", &find).await?;
        let Some(folder) = message
            .at(&["RootFolder", "Folders"])
            .into_iter()
            .flat_map(|folders| &folders.children)
            .find(|folder| folder.text_of("DisplayName") == Some(super::FOLDER))
        else {
            return Ok(None);
        };
        let hidden = folder
            .children_named("ExtendedProperty")
            .any(|property| property.flag("Value") == Some(true));
        let id = folder
            .child("FolderId")
            .ok_or_else(|| anyhow!("FindFolder named the notes folder without its FolderId"))?;
        Ok(Some((id.clone(), hidden)))
    }
}

/// The `Id` of the `FolderId` or `ItemId` element `id`, escaped for a
/// request.
fn id_attr(id: &Element) -> String {
    xml::escape(id.attr("Id").unwrap_or_default()).into_owned()
}

impl<F: EwsFetch> NotesFolder for EwsNotesFolder<F> {
    /// Find the folder, hide it when it is visible, or create it hidden.
    async fn open(&mut self) -> Result<()> {
        let id = match self.find().await? {
            Some((id, true)) => id_attr(&id),
            Some((id, false)) => {
                let change_key = id
                    .attr("ChangeKey")
                    .map(|key| format!(" ChangeKey=\"{}\"", xml::escape(key)))
                    .unwrap_or_default();
                let id = id_attr(&id);
                let update = format!(
                    "<m:UpdateFolder><m:FolderChanges><t:FolderChange>\
                     <t:FolderId Id=\"{id}\"{change_key}/><t:Updates><t:SetFolderField>{HIDDEN}\
                     <t:Folder>{HIDDEN_TRUE}</t:Folder></t:SetFolderField></t:Updates>\
                     </t:FolderChange></m:FolderChanges></m:UpdateFolder>"
                );
                self.only("UpdateFolder", &update).await?;
                log::info!("[notes] the notes folder is now hidden from Outlook");
                id
            }
            None => {
                let create = format!(
                    "<m:CreateFolder><m:ParentFolderId>\
                     <t:DistinguishedFolderId Id=\"msgfolderroot\"/></m:ParentFolderId>\
                     <m:Folders><t:Folder><t:FolderClass>IPF.Note</t:FolderClass>\
                     <t:DisplayName>{}</t:DisplayName>{HIDDEN_TRUE}</t:Folder></m:Folders>\
                     </m:CreateFolder>",
                    xml::escape(super::FOLDER)
                );
                let message = self.only("CreateFolder", &create).await?;
                let id = message
                    .at(&["Folders", "Folder", "FolderId"])
                    .ok_or_else(|| anyhow!("CreateFolder answered no FolderId"))?;
                id_attr(id)
            }
        };
        self.folder = Some(id);
        Ok(())
    }

    /// Every message by its `ItemId` and `InternetMessageId`, page by page
    /// until the server says the last one is in.
    async fn entries(&mut self) -> Result<Vec<Entry>> {
        let folder = self.folder()?;
        let (mut entries, mut offset) = (Vec::new(), 0);
        loop {
            let find = format!(
                "<m:FindItem Traversal=\"Shallow\"><m:ItemShape>\
                 <t:BaseShape>IdOnly</t:BaseShape><t:AdditionalProperties>\
                 <t:FieldURI FieldURI=\"message:InternetMessageId\"/></t:AdditionalProperties>\
                 </m:ItemShape><m:IndexedPageItemView MaxEntriesReturned=\"{PAGE}\" \
                 Offset=\"{offset}\" BasePoint=\"Beginning\"/><m:ParentFolderIds>\
                 <t:FolderId Id=\"{folder}\"/></m:ParentFolderIds></m:FindItem>"
            );
            let message = self.only("FindItem", &find).await?;
            let root = message
                .child("RootFolder")
                .ok_or_else(|| anyhow!("FindItem answered no RootFolder"))?;
            let page: Vec<Entry> = root
                .child("Items")
                .into_iter()
                .flat_map(|items| &items.children)
                .filter_map(|item| {
                    Some(Entry {
                        handle: parse::id_of(item)?.to_string(),
                        message_id: item.text_of("InternetMessageId")?.to_string(),
                    })
                })
                .collect();
            let counted = root.child("Items").map_or(0, |items| items.children.len());
            entries.extend(page);
            offset += counted;
            let last = root.attr("IncludesLastItemInRange") != Some("false");
            if last || counted == 0 {
                return Ok(entries);
            }
        }
    }

    async fn fetch(&mut self, handle: &str) -> Result<Option<Vec<u8>>> {
        let get = format!(
            "<m:GetItem><m:ItemShape><t:BaseShape>IdOnly</t:BaseShape>\
             <t:IncludeMimeContent>true</t:IncludeMimeContent></m:ItemShape>\
             <m:ItemIds><t:ItemId Id=\"{}\"/></m:ItemIds></m:GetItem>",
            xml::escape(handle)
        );
        let answer = self.session.call(&get).await?;
        let message = match parse::only_message(&answer, "GetItem") {
            Err(AnswerError::Refused(e)) if e.code == ITEM_NOT_FOUND => return Ok(None),
            other => other.map_err(|e| anyhow!(e.sentence("GetItem")))?,
        };
        let mime = message
            .child("Items")
            .and_then(|items| items.children.first())
            .and_then(|item| item.child("MimeContent"))
            .ok_or_else(|| anyhow!("GetItem answered no MimeContent for a note"))?;
        let raw = base64::engine::general_purpose::STANDARD
            .decode(mime.text.trim())
            .map_err(|e| anyhow!("GetItem answered a note's MimeContent unreadable: {e}"))?;
        Ok(Some(raw))
    }

    async fn append(&mut self, raw: &[u8]) -> Result<()> {
        let folder = self.folder()?;
        let create = format!(
            "<m:CreateItem MessageDisposition=\"SaveOnly\"><m:SavedItemFolderId>\
             <t:FolderId Id=\"{folder}\"/></m:SavedItemFolderId><m:Items><t:Message>\
             <t:MimeContent CharacterSet=\"UTF-8\">{}</t:MimeContent>\
             <t:IsRead>true</t:IsRead></t:Message></m:Items></m:CreateItem>",
            base64::engine::general_purpose::STANDARD.encode(raw)
        );
        self.only("CreateItem", &create).await.map(|_| ())
    }

    /// Remove the items for good, in one DeleteItem; one gone already is
    /// no error.
    async fn delete(&mut self, handles: &[String]) -> Result<()> {
        if handles.is_empty() {
            return Ok(());
        }
        let ids: String = handles
            .iter()
            .map(|id| format!("<t:ItemId Id=\"{}\"/>", xml::escape(id)))
            .collect();
        let delete = format!(
            "<m:DeleteItem DeleteType=\"HardDelete\"><m:ItemIds>{ids}</m:ItemIds></m:DeleteItem>"
        );
        let answer = self.session.call(&delete).await?;
        let messages = parse::messages(&answer, "DeleteItem")
            .map_err(|e| anyhow!(e.sentence("DeleteItem")))?;
        for message in messages {
            match message {
                Err(e) if e.code != ITEM_NOT_FOUND => {
                    return Err(anyhow!(AnswerError::Refused(e).sentence("DeleteItem")))
                }
                _ => {}
            }
        }
        Ok(())
    }
}
