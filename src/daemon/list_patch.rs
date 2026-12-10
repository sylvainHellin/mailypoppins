//! `list.patch`: the rows one user action changed in one mailbox, published
//! after the store committed them (D3b).
//!
//! A write path that changed rows builds one [`ListPatch`] per mailbox it
//! touched with [`build`], on the store connection it already holds, and
//! publishes it with [`publish`] after its old `state.remove` and
//! `state.invalidate` events. An `insert` or `update` carries the row as
//! `message.list_window` would answer it, read by id ([`window::dated_row_by_id`],
//! one indexed read per row); a `remove` carries the `id` and the `ord` the
//! row had, which the caller knows without a read when the row only moved
//! (a move keeps `date_sort` and the row id) and reads before the commit when
//! the row is deleted.
//!
//! Past [`LIST_PATCH_MAX_OPS`] changes the patch is one `reset` and no row is
//! read; past [`LIST_PATCH_MAX_BYTES`] of serialised ops it is one `reset` too.

use std::path::Path;

use anyhow::Result;
use mp_protocol::listing::{
    ListFlags, ListPatch, ListPatchOp, ListRow, LIST_PATCH_MAX_BYTES, LIST_PATCH_MAX_OPS,
};

use crate::selector::{Selector, Twins};
use crate::store::read::DatedRow;
use crate::store::window::{self, key_of_row};
use crate::store::Store;

use super::notes::NoteMarks;
use super::state::events::Event;
use super::state::CanonicalState;

/// One row a user action changed in one mailbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// The row `id` joined the mailbox: read and sent whole.
    Insert {
        /// The row id, which a move keeps.
        id: i64,
        /// The row's `Message-ID`, for its twin probe.
        message_id: String,
    },
    /// The row `id` changed in place: read and sent whole.
    Update {
        /// The row id.
        id: i64,
        /// The row's `Message-ID`, for its twin probe.
        message_id: String,
    },
    /// The row `id` left the mailbox from `ord`.
    Remove {
        /// The row id.
        id: i64,
        /// The place it had, `[date_sort, id]`.
        ord: [i64; 2],
    },
}

/// A listed row as a window and a patch send it: one row type for both.
pub fn list_row(account: &str, dated: &DatedRow, twins: &Twins, marks: &NoteMarks) -> ListRow {
    let (row, _) = dated;
    let flags = row.flags();
    let (date, id) = key_of_row(dated);
    ListRow {
        date_display: row.date_display.clone().unwrap_or_default(),
        flags: ListFlags {
            seen: flags.seen,
            answered: flags.answered,
            forwarded: flags.forwarded,
            flagged: flags.flagged,
        },
        from: row.from.clone().unwrap_or_default(),
        has_attachments: row.has_attachments,
        id: row.id,
        is_invite: row.is_invite,
        key: Selector::for_listed(account, row, twins).listed_key(),
        note: marks.of_message(account, row),
        ord: [date, id],
        subject: row.subject.clone().unwrap_or_default(),
        to: row.to.clone().unwrap_or_default(),
    }
}

/// The `ord` a row has, `[date_sort, id]`, from its stored row.
pub fn ord_of(dated: &DatedRow) -> [i64; 2] {
    let (date, id) = key_of_row(dated);
    [date, id]
}

/// The patch of `changes` in `account`/`mailbox`, read on `store` after the
/// commit, with the mailbox's total.
///
/// A row an `insert` or `update` names that the store no longer holds (a
/// later call removed it before this read) is left out: the call that
/// removed it publishes its own `remove`.
pub fn build(
    store: &Store,
    account: &str,
    mailbox: &str,
    changes: &[Change],
    notes: &Path,
) -> Result<ListPatch> {
    let total = window::mailbox_total(store, account, mailbox)?;
    let ops = if changes.len() > LIST_PATCH_MAX_OPS {
        vec![ListPatchOp::Reset]
    } else {
        // Read once per call, and only when a row is sent whole.
        let marks = changes
            .iter()
            .any(|c| !matches!(c, Change::Remove { .. }))
            .then(|| NoteMarks::load(notes))
            .unwrap_or_default();
        let mut ops = Vec::with_capacity(changes.len());
        for change in changes {
            match change {
                Change::Remove { id, ord } => ops.push(ListPatchOp::Remove { id: *id, ord: *ord }),
                Change::Insert { id, message_id } | Change::Update { id, message_id } => {
                    let Some((dated, twin)) = window::dated_row_by_id(store, *id, message_id)?
                    else {
                        continue;
                    };
                    let mut twins = Twins::default();
                    if twin {
                        twins.insert(&dated.0.mailbox, &dated.0.message_id);
                    }
                    let row = list_row(account, &dated, &twins, &marks);
                    ops.push(if matches!(change, Change::Insert { .. }) {
                        ListPatchOp::Insert { row }
                    } else {
                        ListPatchOp::Update { row }
                    });
                }
            }
        }
        capped(ops)
    };
    Ok(ListPatch {
        account: account.to_string(),
        mailbox: mailbox.to_string(),
        total,
        ops,
    })
}

/// The two patches of a move of `rows` (id and `Message-ID`) from `source`
/// into `destination`, read on `store` after the commit: a `remove` in the
/// source and an `insert` in the destination per row, each row read once.
///
/// A move keeps the row id and `date_sort`, so the `ord` the row had in the
/// source is the one it has now. A row the store no longer holds, or holds
/// in another mailbox than `destination` (a later call moved it on), is left
/// out of both: that call publishes its own.
pub fn build_move(
    store: &Store,
    account: &str,
    source: &str,
    destination: &str,
    rows: &[(i64, &str)],
    notes: &Path,
) -> Result<(ListPatch, ListPatch)> {
    let patch = |mailbox: &str, ops| -> Result<ListPatch> {
        Ok(ListPatch {
            account: account.to_string(),
            mailbox: mailbox.to_string(),
            total: window::mailbox_total(store, account, mailbox)?,
            ops,
        })
    };
    if rows.len() > LIST_PATCH_MAX_OPS {
        return Ok((
            patch(source, vec![ListPatchOp::Reset])?,
            patch(destination, vec![ListPatchOp::Reset])?,
        ));
    }
    let marks = NoteMarks::load(notes);
    let (mut removes, mut inserts) = (Vec::new(), Vec::new());
    for (id, message_id) in rows {
        let Some((dated, twin)) = window::dated_row_by_id(store, *id, message_id)? else {
            continue;
        };
        if dated.0.mailbox != destination {
            continue;
        }
        let mut twins = Twins::default();
        if twin {
            twins.insert(&dated.0.mailbox, &dated.0.message_id);
        }
        removes.push(ListPatchOp::Remove {
            id: *id,
            ord: ord_of(&dated),
        });
        inserts.push(ListPatchOp::Insert {
            row: list_row(account, &dated, &twins, &marks),
        });
    }
    Ok((
        patch(source, capped(removes))?,
        patch(destination, capped(inserts))?,
    ))
}

/// [`build_move`] then [`publish`] of the source's patch and then the
/// destination's, logging a failed read as [`build_and_publish`] does.
pub fn publish_move(
    canonical: &CanonicalState,
    store: &Store,
    account: &str,
    source: &str,
    destination: &str,
    rows: &[(i64, &str)],
    notes: &Path,
) {
    if rows.is_empty() {
        return;
    }
    match build_move(store, account, source, destination, rows, notes) {
        Ok((from, into)) => {
            publish(canonical, &from);
            publish(canonical, &into);
        }
        Err(e) => log::warn!(
            "[list.patch] could not read the move of {account}/{source} into {destination}: {e:#}"
        ),
    }
}

/// The patches of `departed` rows moved into `destination` from whatever
/// mailboxes they were in, for a caller that reads them where it holds the
/// store and publishes them later: per source mailbox, in the order the rows
/// name them, its `remove` patch then the destination's `insert` patch. A
/// failed read is logged and leaves that source's pair out.
pub fn build_departures(
    store: &Store,
    account: &str,
    destination: &str,
    departed: &[crate::store::write::MutatedRow],
    notes: &Path,
) -> Vec<ListPatch> {
    let mut sources: Vec<&str> = Vec::new();
    for row in departed {
        if !sources.contains(&row.mailbox.as_str()) {
            sources.push(&row.mailbox);
        }
    }
    let mut patches = Vec::new();
    for source in sources {
        let rows: Vec<(i64, &str)> = departed
            .iter()
            .filter(|row| row.mailbox == source)
            .map(|row| (row.id, row.message_id.as_str()))
            .collect();
        match build_move(store, account, source, destination, &rows, notes) {
            Ok((from, into)) => patches.extend([from, into]),
            Err(e) => log::warn!(
                "[list.patch] could not read the move of {account}/{source} into \
                 {destination}: {e:#}"
            ),
        }
    }
    patches
}

/// `ops`, or one `reset` when they pass [`LIST_PATCH_MAX_OPS`] or their
/// serialised form passes [`LIST_PATCH_MAX_BYTES`].
fn capped(ops: Vec<ListPatchOp>) -> Vec<ListPatchOp> {
    let too_long = ops.len() > LIST_PATCH_MAX_OPS
        || serde_json::to_vec(&ops).map_or(true, |bytes| bytes.len() > LIST_PATCH_MAX_BYTES);
    if too_long {
        vec![ListPatchOp::Reset]
    } else {
        ops
    }
}

/// Publish `patch`, unless it carries no op.
pub fn publish(canonical: &CanonicalState, patch: &ListPatch) {
    if patch.ops.is_empty() {
        return;
    }
    match serde_json::to_value(patch) {
        Ok(payload) => {
            canonical.publish(Event::Patch { payload });
        }
        Err(e) => log::warn!(
            "[list.patch] could not serialise the patch of {}/{}: {e}",
            patch.account,
            patch.mailbox
        ),
    }
}

/// [`build`] then [`publish`], logging a failed read rather than failing the
/// call: the action has committed, and a client that misses the patch still
/// hears the old events.
pub fn build_and_publish(
    canonical: &CanonicalState,
    store: &Store,
    account: &str,
    mailbox: &str,
    changes: &[Change],
    notes: &Path,
) {
    if changes.is_empty() {
        return;
    }
    match build(store, account, mailbox, changes, notes) {
        Ok(patch) => publish(canonical, &patch),
        Err(e) => log::warn!("[list.patch] could not read the patch of {account}/{mailbox}: {e:#}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: i64, subject: String) -> ListRow {
        ListRow {
            id,
            key: format!("m{id}@example.com"),
            ord: [1_700_000_000, id],
            subject,
            ..ListRow::default()
        }
    }

    /// More changes than a patch carries are one `reset`, and its rows are
    /// not read: `build` on a store that holds none of them still answers.
    #[test]
    fn list_patch_past_200_ops_is_one_reset() {
        let removes: Vec<ListPatchOp> = (0..=LIST_PATCH_MAX_OPS as i64)
            .map(|id| ListPatchOp::Remove { id, ord: [0, id] })
            .collect();
        assert_eq!(capped(removes.clone()), vec![ListPatchOp::Reset]);
        assert_eq!(capped(removes[..LIST_PATCH_MAX_OPS].to_vec()).len(), 200);

        let dir = tempfile::TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let changes: Vec<Change> = (0..=LIST_PATCH_MAX_OPS as i64)
            .map(|id| Change::Update {
                id,
                message_id: format!("<m{id}@x>"),
            })
            .collect();
        let patch = build(&store, "a", "inbox", &changes, &dir.path().join("notes.md")).unwrap();
        assert_eq!(patch.ops, vec![ListPatchOp::Reset]);
        assert_eq!(patch.total, 0);
    }

    /// Ops whose JSON passes 64 kB are one `reset`, under 200 ops.
    #[test]
    fn list_patch_past_64_kb_is_one_reset() {
        let long = "s".repeat(LIST_PATCH_MAX_BYTES / 10);
        let ops: Vec<ListPatchOp> = (0..10)
            .map(|id| ListPatchOp::Update {
                row: row(id, long.clone()),
            })
            .collect();
        assert!(serde_json::to_vec(&ops).unwrap().len() > LIST_PATCH_MAX_BYTES);
        assert_eq!(capped(ops), vec![ListPatchOp::Reset]);

        let fits: Vec<ListPatchOp> = (0..9)
            .map(|id| ListPatchOp::Update {
                row: row(id, long.clone()),
            })
            .collect();
        assert!(serde_json::to_vec(&fits).unwrap().len() <= LIST_PATCH_MAX_BYTES);
        assert_eq!(capped(fits.clone()), fits);
    }
}
