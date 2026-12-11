//! Tests of the patch folds (T3): each fold over a held list ends with the
//! rows and the order a fresh read of the same state lists.

use std::collections::HashSet;

use mp_core::selector::Selector;
use mp_protocol::listing::{
    ConversationPatch, ConversationPatchOp, ConversationRow, ListFlags, ListPatch, ListPatchOp,
    ListRow, MessageFlags, MessageListRow,
};

use crate::app::{entry_from_conversation, entry_from_row, ConvRole, EmailEntry, MessageRef};
use crate::patch::{
    fold_conversation_patch, fold_list_patch, sort_stamp, splice_members, Folded, Patches,
    CONVERSATION_PATCH_COMPLETE, LIST_PATCH_COMPLETE,
};

const ACCOUNT: &str = "work";
const MAILBOX: &str = "inbox";
/// 2024-01-01T10:00:00Z.
const DAY_ONE: i64 = 1_704_103_200;

fn date(day: i64) -> String {
    format!("{day:02} Jan 2024 10:00:00 +0000")
}

fn stamp(day: i64) -> i64 {
    DAY_ONE + (day - 1) * 86_400
}

fn row(id: i64, day: i64, seen: bool) -> ListRow {
    ListRow {
        date_display: date(day),
        flags: ListFlags {
            seen,
            ..ListFlags::default()
        },
        from: format!("Sender {id} <s{id}@example.com>"),
        id,
        key: format!("k{id}"),
        ord: [stamp(day), id],
        subject: format!("Subject {id}"),
        to: "me@example.com".into(),
        ..ListRow::default()
    }
}

/// The entry a fresh `message.list_stream` lists for `row`.
fn listed(row: &ListRow) -> EmailEntry {
    entry_from_row(
        MessageListRow {
            id: row.id,
            from: row.from.clone(),
            to: row.to.clone(),
            subject: row.subject.clone(),
            date_display: row.date_display.clone(),
            flags: MessageFlags::from(row.flags),
            selector: format!("{}{}", Selector::mailbox_prefix(ACCOUNT, MAILBOX), row.key),
            ..MessageListRow::default()
        },
        "inbox",
    )
}

/// A fresh flat read of `rows`: newest first, the higher id first on a tie.
fn fresh(rows: &[ListRow]) -> Vec<EmailEntry> {
    let mut rows = rows.to_vec();
    rows.sort_by_key(|row| std::cmp::Reverse(row.ord));
    rows.iter().map(listed).collect()
}

fn patch(total: u64, ops: Vec<ListPatchOp>) -> ListPatch {
    ListPatch {
        account: ACCOUNT.into(),
        mailbox: MAILBOX.into(),
        total,
        ops,
    }
}

fn dump(entries: &[EmailEntry]) -> String {
    format!("{entries:#?}")
}

#[test]
fn the_stamp_reads_back_the_listing_order() {
    assert_eq!(sort_stamp(&listed(&row(1, 3, false)).date_sort), stamp(3));
    assert_eq!(sort_stamp(""), 0);
}

#[test]
fn an_update_edits_the_row_in_place() {
    let before = [row(1, 1, false), row(2, 2, false), row(3, 3, false)];
    let mut held = fresh(&before);
    let read = row(2, 2, true);
    let folded = fold_list_patch(
        &mut held,
        &patch(3, vec![ListPatchOp::Update { row: read.clone() }]),
    );
    assert_eq!(folded, Folded::Applied);
    assert_eq!(
        dump(&held),
        dump(&fresh(&[row(1, 1, false), read, row(3, 3, false)]))
    );
}

#[test]
fn an_update_keeps_the_recipients_a_patch_row_lacks() {
    let mut held = fresh(&[row(1, 1, false)]);
    held[0].cc = Some("cc@example.com".into());
    let folded = fold_list_patch(
        &mut held,
        &patch(
            1,
            vec![ListPatchOp::Update {
                row: row(1, 1, true),
            }],
        ),
    );
    assert_eq!(folded, Folded::Applied);
    assert!(held[0].read);
    assert_eq!(held[0].cc.as_deref(), Some("cc@example.com"));
}

#[test]
fn an_update_with_a_new_ord_moves_the_row() {
    let mut held = fresh(&[row(1, 1, false), row(2, 2, false), row(3, 3, false)]);
    let moved = row(1, 4, false);
    let folded = fold_list_patch(
        &mut held,
        &patch(3, vec![ListPatchOp::Update { row: moved.clone() }]),
    );
    assert_eq!(folded, Folded::Applied);
    assert_eq!(
        dump(&held),
        dump(&fresh(&[moved, row(2, 2, false), row(3, 3, false)]))
    );
}

#[test]
fn an_insert_lands_at_its_place_and_ties_break_on_the_id() {
    let mut held = fresh(&[row(1, 1, false), row(3, 3, false), row(5, 3, false)]);
    let ops = vec![
        ListPatchOp::Insert {
            row: row(2, 2, false),
        },
        ListPatchOp::Insert {
            row: row(4, 3, false),
        },
        ListPatchOp::Insert {
            row: row(9, 9, false),
        },
        ListPatchOp::Insert {
            row: row(0, 1, false),
        },
    ];
    let folded = fold_list_patch(&mut held, &patch(7, ops));
    assert_eq!(folded, Folded::Applied);
    let all = [1, 3, 5, 2, 4, 9, 0].map(|id| match id {
        1 | 0 => row(id, 1, false),
        2 => row(id, 2, false),
        9 => row(id, 9, false),
        _ => row(id, 3, false),
    });
    assert_eq!(dump(&held), dump(&fresh(&all)));
}

#[test]
fn an_insert_of_a_held_row_replaces_it() {
    let mut held = fresh(&[row(1, 1, false), row(2, 2, false)]);
    let again = row(2, 2, true);
    let folded = fold_list_patch(
        &mut held,
        &patch(2, vec![ListPatchOp::Insert { row: again.clone() }]),
    );
    assert_eq!(folded, Folded::Applied);
    assert_eq!(dump(&held), dump(&fresh(&[row(1, 1, false), again])));
}

#[test]
fn an_update_of_a_row_not_held_does_nothing() {
    let before = [row(1, 1, false)];
    let mut held = fresh(&before);
    let folded = fold_list_patch(
        &mut held,
        &patch(
            1,
            vec![ListPatchOp::Update {
                row: row(7, 2, true),
            }],
        ),
    );
    assert_eq!(folded, Folded::Applied);
    assert_eq!(dump(&held), dump(&fresh(&before)));
}

#[test]
fn a_remove_drops_the_row_and_a_replayed_one_nothing() {
    let mut held = fresh(&[row(1, 1, false), row(2, 2, false)]);
    let remove = ListPatchOp::Remove {
        id: 2,
        ord: [stamp(2), 2],
    };
    let folded = fold_list_patch(&mut held, &patch(1, vec![remove.clone(), remove]));
    assert_eq!(folded, Folded::Applied);
    assert_eq!(dump(&held), dump(&fresh(&[row(1, 1, false)])));
}

#[test]
fn a_reset_an_unknown_op_or_a_wrong_total_reads_again() {
    for ops in [vec![ListPatchOp::Reset], vec![ListPatchOp::Unknown]] {
        let mut held = fresh(&[row(1, 1, false)]);
        assert_eq!(fold_list_patch(&mut held, &patch(1, ops)), Folded::Reread);
    }
    let mut held = fresh(&[row(1, 1, false)]);
    let ops = vec![ListPatchOp::Update {
        row: row(1, 1, true),
    }];
    assert_eq!(fold_list_patch(&mut held, &patch(2, ops)), Folded::Reread);
}

#[test]
fn an_undated_row_to_place_reads_again() {
    let mut held = fresh(&[row(1, 1, false)]);
    let mut undated = row(2, 1, false);
    undated.date_display = String::new();
    undated.ord = [0, 2];
    let ops = vec![ListPatchOp::Insert { row: undated }];
    assert_eq!(fold_list_patch(&mut held, &patch(2, ops)), Folded::Reread);
}

// --- conversations ---------------------------------------------------

fn conv(thread: &str, latest: i64, day: i64, count: u64, unread: u64) -> ConversationRow {
    ConversationRow {
        count,
        date_display: date(day),
        flagged: false,
        latest: MessageListRow {
            id: latest,
            from: format!("Sender {latest} <s{latest}@example.com>"),
            subject: format!("Thread {thread}"),
            date_display: date(day),
            selector: format!("{ACCOUNT}/{MAILBOX}/k{latest}"),
            flags: MessageFlags {
                seen: unread == 0,
                ..MessageFlags::default()
            },
            ..MessageListRow::default()
        },
        mailboxes: vec![MAILBOX.into()],
        member_ids: vec![latest],
        ord: Some([stamp(day), latest]),
        thread_id: thread.into(),
        unread,
        ..ConversationRow::default()
    }
}

fn fresh_conversations(rows: &[ConversationRow]) -> Vec<EmailEntry> {
    let mut rows = rows.to_vec();
    rows.sort_by_key(|row| std::cmp::Reverse(row.ord));
    rows.into_iter()
        .map(|row| entry_from_conversation(row, "inbox"))
        .collect()
}

fn conv_patch(ops: Vec<ConversationPatchOp>) -> ConversationPatch {
    ConversationPatch {
        account: ACCOUNT.into(),
        mailbox: MAILBOX.into(),
        ops,
    }
}

fn member(id: i64, thread: &str) -> EmailEntry {
    EmailEntry {
        msg: Some(MessageRef::new(id)),
        conv: Some(ConvRole::Member {
            thread_id: thread.into(),
            mailbox: MAILBOX.into(),
            own: false,
        }),
        ..listed(&row(id, 1, true))
    }
}

#[test]
fn a_set_replaces_the_conversation_at_its_new_place() {
    let mut held = fresh_conversations(&[
        conv("a", 1, 1, 1, 1),
        conv("b", 2, 2, 1, 0),
        conv("c", 3, 3, 1, 0),
    ]);
    let newer = conv("a", 9, 4, 2, 0);
    let set = ConversationPatchOp::Set {
        thread_id: "a".into(),
        rows: vec![newer.clone()],
    };
    let folded = fold_conversation_patch(&mut held, &conv_patch(vec![set]), &HashSet::new());
    assert_eq!(folded.folded, Folded::Applied);
    assert!(folded.expand.is_empty());
    assert_eq!(
        dump(&held),
        dump(&fresh_conversations(&[
            newer,
            conv("b", 2, 2, 1, 0),
            conv("c", 3, 3, 1, 0)
        ]))
    );
}

#[test]
fn a_remove_drops_the_header_and_its_members() {
    let mut held = fresh_conversations(&[conv("a", 1, 1, 1, 0), conv("b", 2, 2, 2, 0)]);
    held.insert(1, member(5, "b"));
    let remove = ConversationPatchOp::Remove {
        thread_id: "b".into(),
    };
    let folded = fold_conversation_patch(&mut held, &conv_patch(vec![remove]), &HashSet::new());
    assert_eq!(folded.folded, Folded::Applied);
    assert_eq!(
        dump(&held),
        dump(&fresh_conversations(&[conv("a", 1, 1, 1, 0)]))
    );
}

#[test]
fn a_set_of_an_expanded_conversation_asks_for_its_members() {
    let mut held = fresh_conversations(&[conv("a", 1, 1, 1, 0), conv("b", 2, 2, 2, 0)]);
    if let Some(ConvRole::Header(h)) = &mut held[0].conv {
        h.expanded = true;
    }
    held.insert(1, member(5, "b"));
    let set = ConversationPatchOp::Set {
        thread_id: "b".into(),
        rows: vec![conv("b", 2, 2, 2, 1)],
    };
    let expanded = HashSet::from(["b".to_string()]);
    let folded = fold_conversation_patch(&mut held, &conv_patch(vec![set]), &expanded);
    assert_eq!(folded.folded, Folded::Applied);
    assert_eq!(folded.expand, vec![("b".to_string(), MessageRef::new(2))]);
    assert_eq!(held.len(), 2, "the stale members are gone");

    splice_members(&mut held, "b", MessageRef::new(2), vec![member(5, "b")]);
    assert!(held[0].header().is_some_and(|h| h.expanded));
    assert_eq!(held[1].msg, Some(MessageRef::new(5)));
    assert_eq!(held.len(), 3);
}

#[test]
fn a_reset_an_unknown_op_or_a_row_without_ord_reads_again() {
    let mut no_ord = conv("a", 1, 1, 1, 0);
    no_ord.ord = None;
    let set = ConversationPatchOp::Set {
        thread_id: "a".into(),
        rows: vec![no_ord],
    };
    for op in [
        ConversationPatchOp::Reset,
        ConversationPatchOp::Unknown,
        set,
    ] {
        let mut held = fresh_conversations(&[conv("a", 1, 1, 1, 0)]);
        let folded = fold_conversation_patch(&mut held, &conv_patch(vec![op]), &HashSet::new());
        assert_eq!(folded.folded, Folded::Reread);
    }
}

#[test]
fn the_contract_is_what_the_bootstrap_names() {
    let mut patches = Patches::default();
    patches.negotiate(&["daemon.events".into()]);
    assert!(!patches.list && !patches.conversations);
    patches.negotiate(&[LIST_PATCH_COMPLETE.into()]);
    assert!(patches.list && !patches.conversations);
    patches.negotiate(&[
        CONVERSATION_PATCH_COMPLETE.into(),
        LIST_PATCH_COMPLETE.into(),
    ]);
    assert!(patches.list && patches.conversations);
}
