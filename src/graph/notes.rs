//! The Graph requests of the notes sync (PERSO-373): find the account's
//! notes folder or create it hidden, list its messages by `Message-ID`, and
//! move a note's message into it. A message is created from MIME, read and
//! removed with the drafts mirror's requests ([`super::drafts`]), since Graph
//! creates MIME only in Drafts; the notes folder over these requests is
//! [`crate::notes_sync::folder::GraphNotesFolder`].
//!
//! Every request asks for immutable ids ([`super::PREFER_IMMUTABLE_ID`]), so
//! the id a create answers with is the one the move and a later listing name.

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;

use super::{message_action_url, GraphClient, GRAPH_BASE};

/// Messages per listing page.
const LIST_PAGE_SIZE: usize = 100;

#[derive(Debug, Deserialize)]
struct Folder {
    id: String,
}

#[derive(Debug, Deserialize)]
struct FolderPage {
    #[serde(default)]
    value: Vec<Folder>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessageEntry {
    id: String,
    #[serde(default)]
    internet_message_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MessagePage {
    #[serde(default)]
    value: Vec<MessageEntry>,
    #[serde(rename = "@odata.nextLink", default)]
    next_link: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Moved {
    id: String,
}

/// The top-level folders named `name`, hidden ones included, which a plain
/// listing leaves out.
fn find_url(name: &str) -> Result<reqwest::Url> {
    let base = format!("{GRAPH_BASE}/me/mailFolders");
    let mut url = reqwest::Url::parse(&base).with_context(|| format!("parsing {base}"))?;
    url.query_pairs_mut()
        .append_pair("includeHiddenFolders", "true")
        .append_pair(
            "$filter",
            &format!("displayName eq '{}'", name.replace('\'', "''")),
        )
        .append_pair("$select", "id,displayName");
    Ok(url)
}

/// Every message of the folder `id`, by its id and `Message-ID`, a page at a
/// time.
fn list_url(folder: &str) -> Result<reqwest::Url> {
    let base = format!("{GRAPH_BASE}/me/mailFolders/{folder}/messages");
    let mut url = reqwest::Url::parse(&base).with_context(|| format!("parsing {base}"))?;
    url.set_query(Some(&format!(
        "$select=id,internetMessageId&$top={LIST_PAGE_SIZE}"
    )));
    Ok(url)
}

async fn status_error(resp: reqwest::Response, what: &str) -> anyhow::Error {
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    anyhow!("{what} failed (HTTP {status}): {body}")
}

/// The `(id, Message-ID)` of every message on the page at `first` and on the
/// pages its `@odata.nextLink` chain names, a message with no `Message-ID`
/// left out. It has no page cap: the folder keeps every tombstone for good,
/// so it outgrows any cap, and a listing that stopped short would be read
/// as versions missing from the folder.
async fn follow_pages<F, Fut>(first: reqwest::Url, mut fetch: F) -> Result<Vec<(String, String)>>
where
    F: FnMut(reqwest::Url) -> Fut,
    Fut: std::future::Future<Output = Result<MessagePage>>,
{
    let mut found = Vec::new();
    let mut next = Some(first);
    while let Some(url) = next {
        let page = fetch(url).await?;
        found.extend(page.value.into_iter().filter_map(|entry| {
            let mid = entry.internet_message_id?;
            (!mid.trim().is_empty()).then_some((entry.id, mid))
        }));
        next = page
            .next_link
            .map(|link| reqwest::Url::parse(&link))
            .transpose()
            .context("parsing the next page of the notes folder")?;
    }
    Ok(found)
}

impl GraphClient {
    /// The id of the top-level folder `name`, hidden or not; `None` when the
    /// mailbox has none.
    pub async fn find_notes_folder(&self, name: &str) -> Result<Option<String>> {
        let what = "Looking the Graph notes folder up";
        let resp = self
            .item_request(reqwest::Method::GET, find_url(name)?)
            .send()
            .await
            .context(what)?;
        if !resp.status().is_success() {
            return Err(status_error(resp, what).await);
        }
        let page: FolderPage = resp
            .json()
            .await
            .with_context(|| format!("{what}: reading the answer"))?;
        Ok(page.value.into_iter().next().map(|folder| folder.id))
    }

    /// Create the top-level folder `name` hidden from Outlook, which Graph
    /// lets set only at creation, and answer with its id. A folder another
    /// machine created just before is found instead.
    pub async fn create_notes_folder(&self, name: &str) -> Result<String> {
        let what = "Creating the Graph notes folder";
        let resp = self
            .create_folder_request(name)
            .send()
            .await
            .context(what)?;
        if resp.status() == reqwest::StatusCode::CONFLICT {
            if let Some(id) = self.find_notes_folder(name).await? {
                return Ok(id);
            }
        }
        if !resp.status().is_success() {
            return Err(status_error(resp, what).await);
        }
        let folder: Folder = resp
            .json()
            .await
            .with_context(|| format!("{what}: reading the answer"))?;
        Ok(folder.id)
    }

    fn create_folder_request(&self, name: &str) -> reqwest::RequestBuilder {
        self.item_request(
            reqwest::Method::POST,
            format!("{GRAPH_BASE}/me/mailFolders"),
        )
        .json(&serde_json::json!({ "displayName": name, "isHidden": true }))
    }

    /// Every message of the folder `folder` as `(id, Message-ID)`; one with
    /// no `Message-ID` is left out.
    pub async fn notes_folder_messages(&self, folder: &str) -> Result<Vec<(String, String)>> {
        follow_pages(list_url(folder)?, |url| self.message_page(url)).await
    }

    async fn message_page(&self, url: reqwest::Url) -> Result<MessagePage> {
        let what = "Listing the Graph notes folder";
        let resp = self
            .item_request(reqwest::Method::GET, url)
            .send()
            .await
            .context(what)?;
        if !resp.status().is_success() {
            return Err(status_error(resp, what).await);
        }
        resp.json()
            .await
            .with_context(|| format!("{what}: reading the answer"))
    }

    /// Move the message `id` into the folder `folder` and answer with its id
    /// there.
    pub async fn move_into(&self, id: &str, folder: &str) -> Result<String> {
        let what = "Moving a note into the Graph notes folder";
        let resp = self.move_request(id, folder).send().await.context(what)?;
        if !resp.status().is_success() {
            return Err(status_error(resp, what).await);
        }
        let moved: Moved = resp
            .json()
            .await
            .with_context(|| format!("{what}: reading the answer"))?;
        Ok(moved.id)
    }

    fn move_request(&self, id: &str, folder: &str) -> reqwest::RequestBuilder {
        self.item_request(reqwest::Method::POST, message_action_url(id, "move"))
            .json(&serde_json::json!({ "destinationId": folder }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::PREFER_IMMUTABLE_ID;

    /// A listing follows `@odata.nextLink` to the last page however many
    /// there are: a folder of 6 000 notes and tombstones, 60 pages, is
    /// listed whole and in order, and a message with no `Message-ID` is left
    /// out.
    #[tokio::test]
    async fn a_listing_follows_every_next_link_to_the_end() {
        const PAGES: usize = 60;
        let page_url = |n: usize| {
            reqwest::Url::parse(&format!(
                "{GRAPH_BASE}/me/mailFolders/notes/messages?page={n}"
            ))
            .unwrap()
        };
        let mut asked = Vec::new();
        let found = follow_pages(page_url(0), |url| {
            let n: usize = url
                .query_pairs()
                .find(|(k, _)| k == "page")
                .unwrap()
                .1
                .parse()
                .unwrap();
            asked.push(n);
            let mut value: Vec<MessageEntry> = (0..LIST_PAGE_SIZE)
                .map(|i| MessageEntry {
                    id: format!("id-{n}-{i}"),
                    internet_message_id: Some(format!("<{n}-{i}@mp>")),
                })
                .collect();
            value.push(MessageEntry {
                id: format!("bare-{n}"),
                internet_message_id: None,
            });
            let next_link = (n + 1 < PAGES).then(|| page_url(n + 1).to_string());
            async move { Ok(MessagePage { value, next_link }) }
        })
        .await
        .unwrap();
        assert_eq!(asked, (0..PAGES).collect::<Vec<_>>());
        assert_eq!(found.len(), PAGES * LIST_PAGE_SIZE);
        assert_eq!(found[0], ("id-0-0".to_string(), "<0-0@mp>".to_string()));
        assert_eq!(
            found.last().unwrap(),
            &("id-59-99".to_string(), "<59-99@mp>".to_string())
        );
    }

    /// The lookup asks for hidden folders too, by the display name, a quote
    /// in it doubled as OData spells it.
    #[test]
    fn the_lookup_finds_a_hidden_folder_by_name() {
        let url = find_url("Mailypoppins Notes").unwrap();
        assert_eq!(url.path(), "/v1.0/me/mailFolders");
        let pairs: Vec<(String, String)> = url.query_pairs().into_owned().collect();
        assert!(pairs.contains(&("includeHiddenFolders".into(), "true".into())));
        assert!(pairs.contains(&(
            "$filter".into(),
            "displayName eq 'Mailypoppins Notes'".into()
        )));
        let quoted = find_url("Kim's").unwrap();
        assert!(quoted
            .query_pairs()
            .any(|(k, v)| k == "$filter" && v == "displayName eq 'Kim''s'"));
    }

    /// The folder is created hidden, the listing reads ids and
    /// `Message-ID`s a page at a time, and the move names the folder; each
    /// asks for immutable ids and carries the token.
    #[test]
    fn every_notes_request_asks_for_immutable_ids() {
        let client = GraphClient::for_tests();
        let create = client
            .create_folder_request("Mailypoppins Notes")
            .build()
            .unwrap();
        assert_eq!(create.method(), reqwest::Method::POST);
        assert_eq!(create.url().path(), "/v1.0/me/mailFolders");
        let body: serde_json::Value =
            serde_json::from_slice(create.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(
            body,
            serde_json::json!({"displayName": "Mailypoppins Notes", "isHidden": true})
        );
        let moved = client.move_request("AAMk-1", "AAMk-notes").build().unwrap();
        assert_eq!(moved.method(), reqwest::Method::POST);
        assert_eq!(moved.url().path(), "/v1.0/me/messages/AAMk-1/move");
        let body: serde_json::Value =
            serde_json::from_slice(moved.body().unwrap().as_bytes().unwrap()).unwrap();
        assert_eq!(body, serde_json::json!({"destinationId": "AAMk-notes"}));
        let list = list_url("AAMk-notes").unwrap();
        assert_eq!(list.path(), "/v1.0/me/mailFolders/AAMk-notes/messages");
        assert_eq!(list.query(), Some("$select=id,internetMessageId&$top=100"));
        let list = client
            .item_request(reqwest::Method::GET, list)
            .build()
            .unwrap();
        for (what, request) in [("create", create), ("move", moved), ("list", list)] {
            assert_eq!(
                request.headers().get("Prefer").map(|v| v.to_str().unwrap()),
                Some(PREFER_IMMUTABLE_ID),
                "{what}"
            );
            assert!(
                request
                    .headers()
                    .contains_key(reqwest::header::AUTHORIZATION),
                "{what}"
            );
        }
    }
}
