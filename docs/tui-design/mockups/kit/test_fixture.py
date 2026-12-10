import sys
import unittest
from datetime import datetime
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import fixture as fx  # noqa: E402
from tuikit import char_width, is_nerd_icon  # noqa: E402


class Fixture(unittest.TestCase):
    def test_clock(self):
        self.assertEqual(fx.NOW, datetime(2026, 12, 10, 9, 41))
        self.assertEqual(fx.NOW.strftime("%A"), "Thursday")

    def test_accounts_and_mailboxes(self):
        self.assertEqual(len(fx.ACCOUNTS), 2)
        self.assertEqual([a.name for a in fx.ACCOUNTS if a.active], ["poppins"])
        names = [m.name for m in fx.MAILBOXES]
        for std in ["Inbox", "Drafts", "Sent", "Archive", "Junk", "Trash"]:
            self.assertIn(std, names)
        self.assertEqual(sum(m.kind == "folder" for m in fx.MAILBOXES), 3)
        self.assertTrue(any(m.unread for m in fx.MAILBOXES))

    def test_inbox_covers_every_state(self):
        msgs = fx.INBOX
        self.assertTrue(25 <= len(msgs) <= 32)
        self.assertEqual(msgs, sorted(msgs, key=lambda m: m.date, reverse=True))
        self.assertTrue(all(m.date <= fx.NOW for m in msgs))
        checks = {
            "unread": lambda m: m.unread,
            "flagged": lambda m: m.flagged,
            "answered": lambda m: m.answered,
            "forwarded": lambda m: m.forwarded,
            "attachment": lambda m: m.attachments == 1,
            "attachments": lambda m: m.attachments > 1,
            "invitation": lambda m: m.invitation,
            "conversation of 5": lambda m: m.members == 5,
            "note open": lambda m: m.note == "open",
            "note handed off": lambda m: m.note == "handed_off",
            "note done": lambda m: m.note == "done",
            "read, no flags": lambda m: not m.flags,
            "long subject": lambda m: len(m.subject) > 100,
            "long sender": lambda m: len(m.sender) > 60,
            "CJK sender": lambda m: any(char_width(c) == 2 for c in m.sender),
            "umlaut subject": lambda m: any(c in m.subject for c in "äöüÄÖÜß"),
        }
        for name, pred in checks.items():
            with self.subTest(name):
                self.assertTrue(any(pred(m) for m in msgs), name)
        self.assertEqual({fx.bucket(m.date) for m in msgs},
                         {"Today", "Yesterday", "This week", "Last week", "Older"})
        for m in msgs:
            self.assertTrue(m.snippet and m.address and "@" in m.address, m)
            for flag in m.flags:
                self.assertIn(flag, fx.ICONS)
            if m.conversation:
                self.assertIn(m.conversation, fx.CONVERSATIONS)

    def test_conversation(self):
        c = fx.CONVERSATION
        self.assertEqual(len(c.members), 5)
        self.assertEqual({m.mailbox for m in c.members}, {"Inbox", "Sent", "Drafts"})
        for m in c.members:
            self.assertTrue(m.sender and m.snippet and isinstance(m.date, datetime))
        self.assertTrue(any(m.conversation == c.id and m.members == 5 for m in fx.INBOX))

    def test_draft_sync_states(self):
        self.assertTrue(all(d.mailbox == "Drafts" for d in fx.DRAFTS))
        self.assertEqual({d.draft_sync for d in fx.DRAFTS}, {"synced", "pending", "conflict", "failed"})

    def test_reader(self):
        r = fx.READER
        self.assertEqual((len(r.to), len(r.cc), len(r.attachments)), (3, 2, 2))
        self.assertTrue(all(a.name and a.size for a in r.attachments))
        self.assertTrue(20 <= len(r.body) <= 32)
        body = "\n".join(r.body)
        self.assertIn("\n\n", body)  # paragraphs
        self.assertTrue(any(line.lstrip().startswith("•") for line in r.body))
        self.assertIn(r.links[0], body)
        self.assertTrue(any(line.startswith("> > ") for line in r.body))  # two levels of quote
        self.assertIn("--", r.body)  # signature separator

    def test_invitation(self):
        e = fx.INVITE_EVENT
        self.assertTrue(fx.INVITATION.invitation)
        self.assertLess(e.start, e.end)
        self.assertTrue(e.location and e.organiser)
        self.assertGreaterEqual(len({a.response for a in e.attendees}), 3)
        self.assertTrue(any(a.organiser for a in e.attendees))
        self.assertEqual(e.my_response, "needs-action")

    def test_week(self):
        ev = fx.WEEK_EVENTS
        self.assertEqual((fx.WEEK[0].isoformat(), fx.WEEK[-1].isoformat()), ("2026-12-07", "2026-12-13"))
        self.assertTrue(12 <= len(ev) <= 16)
        self.assertEqual({e.calendar for e in ev}, {c.name for c in fx.CALENDARS})
        self.assertTrue(all(fx.WEEK[0] <= e.start.date() <= fx.WEEK[-1] for e in ev))
        self.assertTrue(any(e.all_day for e in ev))
        self.assertTrue(any(e.status == "cancelled" for e in ev))
        self.assertTrue(any(e.status == "tentative" for e in ev))
        timed = [e for e in ev if not e.all_day]
        self.assertTrue(any(a.start < b.end and b.start < a.end
                            for i, a in enumerate(timed) for b in timed[i + 1:]), "no overlap")

    def test_palette_hints_icons(self):
        self.assertGreaterEqual(len(fx.PALETTE), 14)
        self.assertTrue(all(c.name and c.keys and c.group for c in fx.PALETTE))
        self.assertGreaterEqual(len(fx.HINTS_MAIL_LIST), 6)
        for name, glyph in fx.ICONS.items():
            self.assertEqual(len(glyph), 1, name)
            self.assertTrue(is_nerd_icon(glyph), name)


if __name__ == "__main__":
    unittest.main()
