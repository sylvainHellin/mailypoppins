//! Settling a drafts-mirror conflict by hand (PERSO-395): the user keeps the
//! text of a conflict copy, written here, or the text of its draft, which is
//! the server's, and the other goes to `drafts/.retired/`.
//!
//! Keeping the local text retires the draft, queues the delete of its server
//! copy as a discard does, and makes the conflict copy a draft of its own
//! with the reconcile's promotion ([`super::reconcile::promote`]): its
//! `conflict_of` cleared, the draft's name taken, its own id kept, so no two
//! files ever hold one id. The next drain pushes it, which puts the local
//! text on the server in place of the copy deleted. Keeping the server's
//! text retires the conflict copy, which was never pushed, and touches
//! nothing else.
//!
//! The Drafts list shows a draft that has a conflict copy in conflict too, so
//! either may be named: a draft resolves its one conflict copy, and one with
//! several is refused with their selectors, each resolved on its own.

use std::path::{Path, PathBuf};

use anyhow::Context;

use super::{local_drafts, LocalDraft};
use crate::config::AccountConfig;
use crate::selector::Selector;
use crate::store::Store;

/// Which side of a conflict the user keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    /// The conflict copy, the text written here.
    Local,
    /// The draft, the text the server holds.
    Server,
}

impl Keep {
    /// The word the wire and the CLI spell it with.
    pub fn word(self) -> &'static str {
        match self {
            Keep::Local => "local",
            Keep::Server => "server",
        }
    }

    /// The side `word` names, `None` for any other word.
    pub fn from_word(word: &str) -> Option<Keep> {
        match word {
            "local" => Some(Keep::Local),
            "server" => Some(Keep::Server),
            _ => None,
        }
    }
}

/// What a resolve left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    /// The draft that stays.
    pub id: String,
    /// Where it is now.
    pub path: PathBuf,
    /// The id of the file that went to `drafts/.retired/`, `None` when the
    /// conflict copy's draft was already gone and nothing went.
    pub dropped: Option<String>,
}

/// Why a resolve did nothing.
#[derive(Debug)]
pub enum ResolveError {
    /// No draft that parses holds the id.
    NotFound,
    /// The draft is not one a resolve applies to; the sentence says why.
    Refused(String),
    Failed(anyhow::Error),
}

impl From<anyhow::Error> for ResolveError {
    fn from(e: anyhow::Error) -> Self {
        ResolveError::Failed(e)
    }
}

/// Settle the conflict of the draft `id` of `account` for the side `keep`:
/// `id` is a conflict copy, or the draft of exactly one.
pub fn resolve(
    store: &Store,
    account: &AccountConfig,
    id: &str,
    keep: Keep,
) -> Result<Resolved, ResolveError> {
    let name = account.name.as_str();
    let selector = |id: &str| Selector::for_draft(name, id).to_string();
    let drafts = local_drafts(name);
    let named = drafts
        .iter()
        .find(|draft| draft.id == id)
        .ok_or(ResolveError::NotFound)?;
    let copy = match &named.draft.frontmatter.conflict_of {
        Some(_) => named,
        None => {
            let copies: Vec<&LocalDraft> = drafts
                .iter()
                .filter(|draft| draft.draft.frontmatter.conflict_of.as_deref() == Some(id))
                .collect();
            match copies.as_slice() {
                [] => {
                    return Err(ResolveError::Refused(format!(
                        "{} is not in conflict",
                        selector(id)
                    )))
                }
                [one] => *one,
                many => {
                    let names: Vec<String> = many.iter().map(|copy| selector(&copy.id)).collect();
                    return Err(ResolveError::Refused(format!(
                        "{} has {} conflict copies ({}); resolve each of them on its own",
                        selector(id),
                        many.len(),
                        names.join(", ")
                    )));
                }
            }
        }
    };
    let original_id = copy.draft.frontmatter.conflict_of.as_deref().unwrap_or("");
    let original = drafts
        .iter()
        .find(|draft| draft.id == original_id && draft.draft.frontmatter.conflict_of.is_none());
    refuse_mid_send(store, account, copy, "resolving it")?;
    if original.is_none() {
        if let Some(path) = unparsed_original(name, &copy.path, original_id) {
            return Err(ResolveError::Refused(format!(
                "{} is the conflict copy of {}, whose file {} does not parse: \
                 fix or close it first",
                selector(&copy.id),
                selector(original_id),
                path.display()
            )));
        }
    }

    match keep {
        Keep::Server => {
            let Some(original) = original else {
                return Err(ResolveError::Refused(format!(
                    "{} is the conflict copy of {}, which is no longer in the drafts \
                     directory: there is no server text to keep, only --keep local",
                    selector(&copy.id),
                    selector(original_id)
                )));
            };
            crate::draft::retire_draft_files(&copy.path)?;
            Ok(Resolved {
                id: original.id.clone(),
                path: original.path.clone(),
                dropped: Some(copy.id.clone()),
            })
        }
        Keep::Local => {
            let dropped = match original {
                Some(original) => {
                    retire_original(store, account, original)?;
                    Some(original.id.clone())
                }
                None => None,
            };
            // A copy saved since it was read stays a conflict copy for now,
            // and the next drain's scan promotes it, its draft being retired.
            let path = super::reconcile::promote(copy)?.unwrap_or_else(|| copy.path.clone());
            Ok(Resolved {
                id: copy.id.clone(),
                path,
                dropped,
            })
        }
    }
}

/// Refuse while an outbox row still holds `draft` by its `id:` or `path:`
/// key: retiring or renaming the file would pull it from under the send.
/// `before` is what the user waits to do.
fn refuse_mid_send(
    store: &Store,
    account: &AccountConfig,
    draft: &LocalDraft,
    before: &str,
) -> Result<(), ResolveError> {
    let keys = [
        format!("id:{}", draft.id),
        format!("path:{}", draft.path.display()),
    ];
    match crate::outbox::active_submission_for_draft(store, &account.name, &keys)? {
        Some((outbox_id, state)) => Err(ResolveError::Refused(format!(
            "{} is mid-send: outbox row {outbox_id} ({state}) still holds it; \
             wait for the send to finish before {before}",
            Selector::for_draft(&account.name, &draft.id)
        ))),
        None => Ok(()),
    }
}

/// The file of `account`'s drafts directory that does not parse and is the
/// draft `original_id` the conflict copy at `copy_path` was split from: the
/// one under the name the copy would take, or one whose `id:` line holds the
/// id. A draft half-typed in an open editor is the usual one.
fn unparsed_original(account: &str, copy_path: &Path, original_id: &str) -> Option<PathBuf> {
    let named = super::reconcile::original_name(copy_path);
    let mut paths: Vec<PathBuf> = std::fs::read_dir(crate::config::drafts_dir(account))
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    paths.sort();
    paths.into_iter().find(|path| {
        let Ok(bytes) = std::fs::read(path) else {
            return false;
        };
        LocalDraft::read(path.clone()).is_none()
            && (named.as_ref() == Some(path)
                || super::reconcile::scanned_id(&String::from_utf8_lossy(&bytes)).as_deref()
                    == Some(original_id))
    })
}

/// Retire the draft `original` whose conflict copy is kept, as a discard
/// does: refused while a send holds it, its server copy's delete queued.
fn retire_original(
    store: &Store,
    account: &AccountConfig,
    original: &LocalDraft,
) -> Result<(), ResolveError> {
    refuse_mid_send(store, account, original, "keeping its conflict copy")?;
    let server_copy = original.draft.frontmatter.server_message_id.clone();
    crate::draft::retire_draft_files(&original.path)?;
    super::push::forget_retired(store, account, &original.id, server_copy.as_deref())
        .with_context(|| format!("forgetting the server copy of {}", original.id))?;
    Ok(())
}
