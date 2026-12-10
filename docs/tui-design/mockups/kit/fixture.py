"""The demo content every design draws: Mary Poppins' made-up mailbox.

Plain data, no drawing. The clock is fixed at NOW (Thursday 10 December
2026, 09:41); the world is the one of clients/tui/src/ui/website_screenshot.rs.

    ACCOUNTS, ACTIVE_ACCOUNT    two accounts, `poppins` active
    MAILBOXES                   the active account's mailboxes with unread counts
    INBOX                       28 Message rows, newest first, every list state
    DRAFTS                      4 drafts, one per draft sync state
    CONVERSATION                5 members across Inbox, Sent and Drafts
    READER                      the opened message for the reading pane
    INVITATION, INVITE_EVENT    an invitation message and its event
    CALENDARS, WEEK, WEEK_EVENTS  Mon 7 to Sun 13 December 2026
    PALETTE, HINTS_MAIL_LIST, HINT_BADGE   command palette and hint bar
    ICONS, THEME, THEME_LIGHT   Nerd Font glyphs by name, the current palettes
    bucket(dt), list_date(dt)   "Today" / "Yesterday" / ... and a short list date
"""

from __future__ import annotations

from dataclasses import dataclass, field
from datetime import date, datetime, timedelta

NOW = datetime(2026, 12, 10, 9, 41)
TODAY = NOW.date()
ME = ("Mary Poppins", "mary@poppins.example")

# --------------------------------------------------------------------------
# Glyphs (from .agents/research/2026-12-10-tui-design-inventory.md, section 4)

ICONS = {
    "unread": "\uf444",  # octicon dot-fill
    "answered": "\U000f045a",
    "forwarded": "\U000f028d",
    "invitation": "\U000f00ed",
    "flag": "\uf024",
    "note_open": "\uf249",
    "note_handed_off": "\uf1d8",
    "note_done": "\uf14a",
    "warning": "\uf071",
    "draft": "\U000f03eb",
    "sync_synced": "\uf0c2",
    "sync_pending": "\uf0ee",
    "sync_conflict": "\uf126",
    "sync_failed": "\uf0e7",
    "attachment": "\uf0c6",
    "checkbox_on": "\U000f0134",
    "checkbox_off": "\U000f0131",
    "inbox": "\U000f0172",
    "drafts": "\U000f03eb",
    "sent": "\U000f046b",
    "archive": "\U000f013c",
    "folder": "\U000f0247",
    "status_only": "\U000f0315",
    "trash": "\U000f0a7a",
    "junk": "\U000f0029",
    "account_check": "\U000f0012",
    "account_multiple": "\U000f0016",
    "email": "\U000f01f0",
    "pill_left": "\ue0b6",
    "pill_right": "\ue0b4",
}
TREE_BRANCH = "  ├ "
TREE_LAST = "  └ "

# The current `mailypoppins` theme (dark, clients/tui/src/theme.rs) and its light twin.
THEME = {
    "bg": "#0C1B33", "surface": "#174A68", "text": "#F4F1E8", "text_muted": "#B4BFCE",
    "text_faint": "#7D8BA3", "border": "#7D8BA3", "border_focused": "#4BA3CC", "panel_bg": "#142A4A",
    "selection": "#FF8A3D", "unread": "#4BA3CC", "unread_count": "#FF8A3D", "accent": "#6DB6DA",
    "accent_alt": "#5CC8C8", "heading": "#D7A2E8", "emphasis": "#F2C14E", "code": "#FF8A3D",
    "success": "#8FD19E", "warning": "#FF7212", "error": "#FF7A85", "info": "#4BA3CC",
}
THEME_LIGHT = {
    "bg": "#F4F1E8", "surface": "#CFE3EE", "text": "#0C1B33", "text_muted": "#46546C",
    "text_faint": "#77839A", "border": "#77839A", "border_focused": "#1F6F93", "panel_bg": "#ECE8DD",
    "selection": "#AA4300", "unread": "#1F6F93", "unread_count": "#B24600", "accent": "#1A6385",
    "accent_alt": "#1C7474", "heading": "#8A3FA0", "emphasis": "#8A6100", "code": "#A04000",
    "success": "#2B7139", "warning": "#B24600", "error": "#B4232E", "info": "#1F6F93",
}

# --------------------------------------------------------------------------
# Accounts and mailboxes


@dataclass
class Account:
    name: str
    address: str
    display_name: str
    unread: int
    active: bool = False


ACCOUNTS = [
    Account("poppins", "mary@poppins.example", "Mary Poppins", 12, active=True),
    Account("cherrytree", "nanny@cherrytree.example", "Nanny, 17 Cherry Tree Lane", 3),
]
ACTIVE_ACCOUNT = ACCOUNTS[0]


@dataclass
class Mailbox:
    name: str
    icon: str
    kind: str  # inbox drafts sent archive junk trash folder
    unread: int
    total: int


MAILBOXES = [
    Mailbox("Inbox", ICONS["inbox"], "inbox", 12, 28),
    Mailbox("Drafts", ICONS["drafts"], "drafts", 4, 4),
    Mailbox("Sent", ICONS["sent"], "sent", 0, 366),
    Mailbox("Archive", ICONS["archive"], "archive", 0, 1284),
    Mailbox("Junk", ICONS["junk"], "junk", 3, 17),
    Mailbox("Trash", ICONS["trash"], "trash", 0, 42),
    Mailbox("Nursery", ICONS["folder"], "folder", 2, 58),
    Mailbox("Bank", ICONS["folder"], "folder", 0, 213),
    Mailbox("Kites and string", ICONS["folder"], "folder", 1, 9),
]

# --------------------------------------------------------------------------
# Messages


@dataclass
class Message:
    id: int
    sender: str
    address: str
    subject: str
    snippet: str
    date: datetime
    mailbox: str = "Inbox"
    unread: bool = False
    flagged: bool = False
    answered: bool = False
    forwarded: bool = False
    attachments: int = 0
    invitation: bool = False
    conversation: str | None = None  # id into CONVERSATIONS
    members: int = 1  # members of its conversation, 1 for a single mail
    note: str | None = None  # "open", "handed_off", "done"
    draft_sync: str | None = None  # "synced", "pending", "conflict", "failed" (Drafts only)
    to: str = "Mary Poppins"

    @property
    def flags(self) -> list[str]:
        """Names of the ICONS this row shows, in the current TUI's order."""
        out = []
        if self.unread:
            out.append("unread")
        if self.invitation:
            out.append("invitation")
        if self.answered:
            out.append("answered")
        if self.forwarded:
            out.append("forwarded")
        if self.flagged:
            out.append("flag")
        if self.note:
            out.append("note_" + self.note)
        if self.attachments:
            out.append("attachment")
        if self.draft_sync:
            out.append("sync_" + self.draft_sync)
        return out


def _d(day: int, hour: int, minute: int, month: int = 12) -> datetime:
    return datetime(2026, month, day, hour, minute)


LONG_SENDER = "The Most Honourable Guild of Chimney Sweeps, Lamplighters and Pavement Artists of Greater London"
LONG_SUBJECT = ("Minutes of the extraordinary general meeting of the Cherry Tree Lane residents' association "
                "concerning the cannon, the kite-flying bylaws, the sugar ration and the umbrella stand")

_rows = [
    # today, Thursday 10 December
    dict(sender="George Banks", address="george@banks.example", subject="Re: Thursday at ten: Q3 ledger and the nursery",
         snippet="Ten o'clock suits me; I will bring the ledger and the receipts for the cabinet.",
         date=_d(10, 9, 12), unread=True, flagged=True, attachments=2, conversation="ledger", members=5),
    dict(sender="Bert", address="bert@cherrytree.example", subject="Chalk pictures for Saturday's fair",
         snippet="I've drawn the countryside by the park gate; bring the children before the rain does.",
         date=_d(10, 8, 47), unread=True),
    dict(sender="Admiral Boom", address="boom@cherrytree.example", subject="The cannon fires at eight sharp, as always",
         snippet="Secure the china and the piano; the morning gun will not wait for anybody.",
         date=_d(10, 7, 59), note="open"),
    dict(sender="Constable Jones", address="jones@police.example", subject="Invitation: Lost property hand-over",
         snippet="Please come to the station to collect the parrot-handled umbrella, Friday 11:00.",
         date=_d(10, 7, 30), unread=True, invitation=True),
    # yesterday, Wednesday 9 December
    dict(sender="Jane Banks", address="jane@banks.example", subject="Re: The kite needs a new tail",
         snippet="Michael says the red ribbon is his, but the tail was my idea, so it's mine really.",
         date=_d(9, 18, 5), answered=True, conversation="kite", members=3),
    dict(sender="Uncle Albert", address="albert@laughing.example", subject="Tea on the ceiling, Sunday?",
         snippet="Do come up, there is cake, and please do not tell me any jokes before we have landed.",
         date=_d(9, 16, 22), unread=True, flagged=True),
    dict(sender="山田 花子", address="hanako@kites.example.jp", subject="凧の注文: 赤い凧を二つ",
         snippet="Two red kites will ship from Kyoto on Monday, with string and a spare tail.",
         date=_d(9, 11, 40), unread=True, attachments=1),
    dict(sender="Ellen", address="ellen@cherrytree.example", subject="Re: Sugar order for the nursery",
         snippet="A spoonful is one thing; forty pounds of it in the pantry is quite another.",
         date=_d(9, 9, 3), forwarded=True, attachments=1, note="handed_off"),
    # earlier this week, Monday 7 and Tuesday 8 December
    dict(sender="Bank of England", address="noreply@boe.example", subject="Your statement for November",
         snippet="Your November statement is ready; the balance stands at tuppence more than in October.",
         date=_d(8, 6, 0), attachments=1),
    dict(sender="Mrs Brill", address="brill@cherrytree.example", subject="Kitchen inventory and the missing spoons",
         snippet="Six teaspoons are gone again and I have my suspicions about the chimney.",
         date=_d(8, 14, 15), unread=True, note="done"),
    dict(sender=LONG_SENDER, address="secretary@sweeps-guild.example", subject="Annual rooftop dance: tickets",
         snippet="Tickets for the rooftop dance are a penny each, sooty boots welcome.",
         date=_d(8, 10, 2)),
    dict(sender="Winifred Banks", address="winifred@votes.example", subject="Votes for Women: meeting minutes",
         snippet="The sashes have arrived; the march leaves from the square at two sharp.",
         date=_d(7, 20, 45), attachments=3, flagged=True),
    dict(sender="Katie Nanna", address="katie@agency.example", subject="Grüße aus Zürich und ein Rückblick",
         snippet="Greetings from Zürich; the new post suits me better than Cherry Tree Lane ever did.",
         date=_d(7, 12, 30), answered=True, forwarded=True),
    dict(sender="Michael Banks", address="michael@banks.example", subject="Tuppence a bag",
         snippet="Can I have tuppence for the bird woman, please? I'll pay it back on my birthday.",
         date=_d(7, 8, 14), unread=True),
    # last week, 30 November to 6 December
    dict(sender="Penguin Waiters", address="hello@penguins.example", subject="Reservation confirmed: tea for four",
         snippet="Your table by the carousel is confirmed for four, raspberry ice included.",
         date=_d(5, 15, 0), invitation=True, answered=True),
    dict(sender="Mr Dawes Senior", address="dawes@fidelity-bank.example", subject=LONG_SUBJECT,
         snippet="The board wishes to discuss the matter of the tuppence with Mr Banks at once.",
         date=_d(4, 17, 50), flagged=True, attachments=1),
    dict(sender="Bird Woman", address="feed@stpauls.example", subject="Feed the birds",
         snippet="The pigeons on the steps of St Paul's thank you for Tuesday's crumbs.",
         date=_d(4, 9, 20)),
    dict(sender="Park Keeper", address="keeper@parks.example", subject="Kite flying permitted on the north lawn",
         snippet="From Monday kites may fly on the north lawn, away from the bandstand.",
         date=_d(3, 13, 5), conversation="kite", members=3, answered=True),
    dict(sender="Mrs Corry", address="corry@gingerbread.example", subject="Gingerbread stars and the paper ones",
         snippet="Keep the gold paper stars; we'll need them for the sky one of these nights.",
         date=_d(2, 16, 40), note="open", attachments=2),
    dict(sender="Neleus", address="neleus@park-statues.example", subject="Re: Lonely in the park",
         snippet="Thank you for the dance; I have been quite still ever since.",
         date=_d(1, 22, 10), answered=True),
    dict(sender="Mr Binnacle", address="binnacle@boom-house.example", subject="Wind's in the east, mist coming in",
         snippet="The weathercock has turned; expect a change by the end of the week.",
         date=_d(30, 7, 45, month=11), unread=True),
    # older
    dict(sender="Miss Andrew", address="andrew@brimstone.example", subject="My arrival and the brimstone and treacle",
         snippet="I shall arrive on the first and expect the nursery to be in perfect order.",
         date=_d(27, 11, 0, month=11), flagged=True, forwarded=True),
    dict(sender="Fannie and Annie", address="corrys@gingerbread.example", subject="Currant buns for the fair",
         snippet="Mother says three dozen, and the big ones are for the Admiral.",
         date=_d(25, 10, 30, month=11), unread=True),
    dict(sender="Bank of England", address="noreply@boe.example", subject="Your statement for October",
         snippet="Your October statement is ready to download.",
         date=_d(8, 6, 0, month=11), attachments=1),
    dict(sender="Ellen", address="ellen@cherrytree.example", subject="Sugar order for the nursery",
         snippet="Forty pounds of sugar arrived this morning; where shall I put it?",
         date=_d(5, 12, 15, month=11), conversation="sugar", members=2),
    dict(sender="Constable Jones", address="jones@police.example", subject="Report: kite in the elm tree",
         snippet="A blue kite has been recovered from the elm tree on the corner; please collect.",
         date=_d(28, 18, 0, month=10), attachments=2),
    dict(sender="Admiral Boom", address="boom@cherrytree.example", subject="Ship's log, October",
         snippet="All quiet on the lane, save for a nanny descending by umbrella on the 14th.",
         date=_d(31, 23, 59, month=10)),
    dict(sender="Uncle Albert", address="albert@laughing.example", subject="A man with a wooden leg named Smith",
         snippet="What was the name of his other leg? I have not stopped laughing since Tuesday.",
         date=_d(12, 15, 30, month=10), note="done", answered=True),
]
INBOX = [Message(id=i + 1, **r) for i, r in enumerate(_rows)]
INBOX.sort(key=lambda m: m.date, reverse=True)


@dataclass
class Member:
    mailbox: str
    sender: str
    address: str
    date: datetime
    snippet: str
    unread: bool = False
    draft_sync: str | None = None


@dataclass
class Conversation:
    id: str
    subject: str
    members: list[Member]


CONVERSATION = Conversation("ledger", "Thursday at ten: Q3 ledger and the nursery", [
    Member("Inbox", "George Banks", "george@banks.example", _d(7, 17, 30),
           "The Q3 household ledger is attached; the nursery ran over again."),
    Member("Sent", *ME, _d(8, 8, 5),
           "The cabinet was a necessity, and so was the sugar. Thursday at ten?"),
    Member("Inbox", "George Banks", "george@banks.example", _d(10, 9, 12),
           "Ten o'clock suits me; I will bring the ledger and the receipts for the cabinet.", unread=True),
    Member("Drafts", *ME, _d(10, 9, 30),
           "Splendid. Jane and Michael will bring the kite, which is on the agenda.", draft_sync="synced"),
    Member("Drafts", *ME, _d(10, 9, 38),
           "And Winifred asks whether the meeting may end by eleven.", draft_sync="pending"),
])
CONVERSATIONS = {
    "ledger": CONVERSATION,
    "kite": Conversation("kite", "The kite needs a new tail", [
        Member("Inbox", "Park Keeper", "keeper@parks.example", _d(3, 13, 5), "Kites may fly on the north lawn."),
        Member("Sent", *ME, _d(8, 19, 0), "We shall need a new tail first."),
        Member("Inbox", "Jane Banks", "jane@banks.example", _d(9, 18, 5), "The tail was my idea."),
    ]),
    "sugar": Conversation("sugar", "Sugar order for the nursery", [
        Member("Inbox", "Ellen", "ellen@cherrytree.example", _d(5, 12, 15, month=11), "Forty pounds arrived."),
        Member("Sent", *ME, _d(5, 14, 0, month=11), "The pantry, top shelf."),
    ]),
}

DRAFTS = [
    Message(101, *ME, subject="Re: Thursday at ten: Q3 ledger and the nursery", to="George Banks",
            snippet=CONVERSATION.members[3].snippet, date=CONVERSATION.members[3].date, mailbox="Drafts",
            conversation="ledger", members=5, draft_sync="synced"),
    Message(102, *ME, subject="Re: Thursday at ten: Q3 ledger and the nursery", to="Winifred Banks",
            snippet=CONVERSATION.members[4].snippet, date=CONVERSATION.members[4].date, mailbox="Drafts",
            conversation="ledger", members=5, draft_sync="pending"),
    Message(103, *ME, subject="Re: Tea on the ceiling, Sunday?", to="Uncle Albert",
            snippet="We should love to; the children promise to keep their feet on the floor.",
            date=_d(9, 21, 15), mailbox="Drafts", draft_sync="conflict"),
    Message(104, *ME, subject="Reference for Katie Nanna", to="Agency for Nannies", attachments=1,
            snippet="Miss Nanna was punctual, brisk, and left without notice.",
            date=_d(8, 22, 40), mailbox="Drafts", draft_sync="failed"),
]

# --------------------------------------------------------------------------
# The opened message (reading pane)


@dataclass
class Attachment:
    name: str
    size: str
    mime: str


@dataclass
class Reader:
    sender: str
    address: str
    to: list[tuple[str, str]]
    cc: list[tuple[str, str]]
    subject: str
    date: datetime
    attachments: list[Attachment]
    body: list[str]
    links: list[str] = field(default_factory=list)


READER = Reader(
    sender="George Banks", address="george@banks.example",
    to=[ME, ("Winifred Banks", "winifred@votes.example"), ("Ellen", "ellen@cherrytree.example")],
    cc=[("Mr Dawes Senior", "dawes@fidelity-bank.example"), ("Mrs Brill", "brill@cherrytree.example")],
    subject="Re: Thursday at ten: Q3 ledger and the nursery",
    date=_d(10, 9, 12),
    attachments=[Attachment("Q3-household-ledger.pdf", "248 KB", "application/pdf"),
                 Attachment("cabinet-receipt.jpg", "1.2 MB", "image/jpeg")],
    body="""Dear Mary,

Ten o'clock suits me. I will bring the ledger and the receipts for the
medicine cabinet, so that we can settle the nursery line once and for all.

Before we meet, could you look at three items:

  • the sugar order (forty pounds seems generous),
  • the kite, string and tail, which Jane and Michael insist on presenting,
  • the chimney sweep's bill, which arrived without an itemised list.

The figures are on the shared ledger page as well:
https://ledger.banks.example/2026/q3?view=nursery

Best regards,
George

On Tue, 8 Dec 2026 at 08:05, Mary Poppins <mary@poppins.example> wrote:
> The cabinet was a necessity, and so was the sugar. Thursday at ten?
>
> On Mon, 7 Dec 2026 at 17:30, George Banks <george@banks.example> wrote:
> > The Q3 household ledger is attached; the nursery ran over again.
> > Could we go through it before I leave for the bank?

--
George Banks
Dawes, Tomes, Mousley, Grubbs Fidelity Fiduciary Bank
17 Cherry Tree Lane, London""".split("\n"),
    links=["https://ledger.banks.example/2026/q3?view=nursery"],
)

# --------------------------------------------------------------------------
# Calendar


@dataclass
class Calendar:
    name: str
    color: str


CALENDARS = [Calendar("Nursery", "#6DB6DA"), Calendar("Banks household", "#D7A2E8")]


@dataclass
class Attendee:
    name: str
    address: str
    response: str  # "accepted", "tentative", "declined", "needs-action"
    organiser: bool = False


@dataclass
class Event:
    title: str
    start: datetime
    end: datetime
    calendar: str
    location: str = ""
    all_day: bool = False
    status: str = "confirmed"  # "confirmed", "tentative", "cancelled"
    organiser: str = ""
    attendees: list[Attendee] = field(default_factory=list)
    my_response: str | None = None  # None when Mary organises it


INVITE_EVENT = Event(
    "Lost property hand-over", _d(11, 11, 0), _d(11, 11, 30), "Nursery",
    location="Police station, Cherry Tree Lane", organiser="Constable Jones",
    attendees=[Attendee("Constable Jones", "jones@police.example", "accepted", organiser=True),
               Attendee("Mary Poppins", "mary@poppins.example", "needs-action"),
               Attendee("Admiral Boom", "boom@cherrytree.example", "tentative"),
               Attendee("Michael Banks", "michael@banks.example", "declined")],
    my_response="needs-action",
)
INVITATION = next(m for m in INBOX if m.invitation and m.sender == "Constable Jones")

WEEK = [date(2026, 12, 7) + timedelta(days=i) for i in range(7)]  # Mon 7 .. Sun 13

WEEK_EVENTS = [
    Event("Bank holiday for the nursery", _d(7, 0, 0), _d(8, 0, 0), "Nursery", all_day=True),
    Event("Votes for Women march", _d(7, 14, 0), _d(7, 16, 0), "Banks household", location="The square"),
    Event("Kite repairs", _d(8, 10, 0), _d(8, 11, 0), "Nursery", location="Nursery"),
    Event("Sugar delivery", _d(8, 15, 0), _d(8, 15, 30), "Banks household", status="cancelled"),
    Event("Feed the birds", _d(9, 8, 30), _d(9, 9, 15), "Nursery", location="St Paul's steps"),
    Event("Tea with Uncle Albert", _d(9, 16, 0), _d(9, 17, 30), "Nursery", location="On the ceiling",
          status="tentative", organiser="Uncle Albert", my_response="tentative"),
    Event("Q3 ledger with George", _d(10, 10, 0), _d(10, 11, 0), "Banks household", location="The study",
          organiser="George Banks", my_response="accepted"),
    Event("Chimney sweep", _d(10, 10, 30), _d(10, 12, 0), "Banks household", location="Rooftops"),
    Event("Chalk pictures with Bert", _d(10, 14, 0), _d(10, 15, 0), "Nursery", location="Park gate"),
    INVITE_EVENT,
    Event("Bank board meeting", _d(11, 15, 0), _d(11, 17, 0), "Banks household",
          location="Fidelity Fiduciary Bank", organiser="Mr Dawes Senior", my_response="declined"),
    Event("Saturday fair", _d(12, 10, 0), _d(12, 13, 0), "Nursery", location="The park"),
    Event("Rooftop dance", _d(12, 20, 0), _d(12, 23, 0), "Nursery", location="Rooftops"),
    Event("Kite flying", _d(13, 11, 0), _d(13, 12, 30), "Nursery", location="North lawn"),
]

# --------------------------------------------------------------------------
# Command palette and hint bar (clients/tui/src/app/keymap.rs, KEYMAP)


@dataclass
class Command:
    name: str
    keys: str
    group: str


PALETTE = [
    Command("Search all mail (sender, subject, body)", "ff", "Find"),
    Command("Show flagged only (toggle)", "fF", "Find"),
    Command("New draft", "cn", "Compose"),
    Command("Send current draft (approve + send)", "x", "Compose"),
    Command("Manage signatures", "cs", "Compose"),
    Command("Reply", "r", "Message"),
    Command("Archive", "a", "Message"),
    Command("Delete", "d", "Message"),
    Command("Go to mailbox (fuzzy picker)", "gf", "Go"),
    Command("Switch account", "ga", "Go"),
    Command("Quick sync", "ss", "Sync"),
    Command("Full sync", "sS", "Sync"),
    Command("Notes for the agent (every account)", "N", "Views"),
    Command("Switch to Calendar view", "Space a", "Views"),
    Command("Toggle activity log", "!", "Views"),
    Command("Zoom / unzoom the focused pane", "z", "Views"),
]

HINT_BADGE = "MAIL"
HINTS_MAIL_LIST = [
    ("j/k", "Navigate"), ("v", "Select"), ("Enter", "Read"), ("r", "Reply"), ("a", "Archive"),
    ("d", "Delete"), ("ff", "Search all mail"), ("cn", "New draft"), (":", "Palette"),
    ("?", "Toggle this help"), ("Space", "Views"),
]

# --------------------------------------------------------------------------
# Helpers


def bucket(dt: datetime) -> str:
    """The date group a list row falls in."""
    d = dt.date()
    monday = TODAY - timedelta(days=TODAY.weekday())
    if d == TODAY:
        return "Today"
    if d == TODAY - timedelta(days=1):
        return "Yesterday"
    if d >= monday:
        return "This week"
    if d >= monday - timedelta(days=7):
        return "Last week"
    return "Older"


def list_date(dt: datetime) -> str:
    """A short date: 09:12 today, Wed this week, 4 Dec this year."""
    b = bucket(dt)
    if b == "Today":
        return dt.strftime("%H:%M")
    if b in ("Yesterday", "This week"):
        return dt.strftime("%a")
    return f"{dt.day} {dt.strftime('%b')}"
