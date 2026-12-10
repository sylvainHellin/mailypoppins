# quiet, the frameless TUI design

quiet is an alternative design for the terminal UI, and it is not built.
The design being built is cards, with rounded frames around each pane (PERSO-429, the TUI redesign).
The two designs may later be offered as two modes of the TUI.
This document specifies quiet in enough detail to build such a second mode.

The figures are mockups drawn cell by cell on the demo fixture, with the clock at Thursday 10 December 2026, 09:41.
[mockups/README.md](mockups/README.md) gives the command that redraws them.
Every number below is a constant in [mockups/quiet/build.py](mockups/quiet/build.py) or a value it prints.

## Idea

Nothing is boxed: panes are told apart by background tone alone, with no frames, no vertical rules and no gutters.
The focused pane sits one step up a ladder of navy tones, with its title in orange, and one orange bar marks the focused row.
Everything else stays in three text weights.

## Palette

Backgrounds, from darkest to lightest:

- shadow `#040A15`: the one-cell shadow right of and below the palette overlay.
- sunken `#091528`: the unfocused sidebar.
- canvas `#0C1B33`: the unfocused list and reader, and the single pane of the narrow screen.
- raised `#142A4A`: the cursor row of an unfocused pane, the active mailbox and view, attachment chips in an unfocused reader.
- focus `#162F56`: the whole focused pane, and the week grid of the calendar.
- overlay `#172F52`: the command palette.
- hairline `#25406A`: the cursor row of the focused pane, count chips, attachment chips in the focused reader, the rule under the palette input, the selected palette row, the event detail card.
- chip_hi `#33568A`: a count chip on the focused cursor row, one step above that row.

Text and marks:

- text `#F4F1E8`: body, senders, subjects of unread mail.
- muted `#B4BFCE`: unfocused pane titles, read subjects, read times, state glyphs, hint labels.
- faint `#7D8BA3`: snippets, addresses, group headers, signature, counters, counts in the palette.
- accent `#FF6700`: the focused pane title, the cursor bar, the unread dot, today in the calendar, the now-line, the palette prompt, the underline under the matched character in palette results.
- link `#6DB6DA`: links in the body, underlined.
- success `#8FD19E`: done notes, synced drafts, accepted invitations.
- error `#FF7A85`: a failed or conflicting draft sync; the fixture has none, so no figure shows it.

Each step of the ladder is about 1.2:1 to 1.3:1 above the one below it.
Raised on canvas measures 1.20:1, focus on canvas 1.29:1 and hairline on focus 1.28:1.
Overlay and focus are almost the same tone (1.01:1).
They never meet, because an open overlay takes the focus from every pane.

Calendar events are filled with the calendar's own colour mixed into the focus tone of the week grid.
A normal event takes 17 percent of the calendar colour, the selected event 22 percent, and a tentative or cancelled event 9 percent.
The selected fill stops at 22 percent because a stronger mix drops muted text under 4.5:1.
The swatch `■` and the tentative edge `░` use the calendar colour unmixed.

`build.py` checks 56 foreground and background pairs against WCAG and exits with an error when one fails.
All 56 pass.
Text, muted, link, success and error need 4.5:1; faint, the cursor bar and the unread dot need 3:1; the orange pane title needs 4.5:1.
The tightest pairs:

- faint on hairline, for labels on the event detail card and a snippet on the focused cursor row: 3.02:1 against 3.0.
- accent on hairline, for the cursor bar and the unread dot on the focused cursor row: 3.56:1 against 3.0.
- faint on focus: 3.87:1 against 3.0.
- accent on focus, for the focused pane title: 4.57:1 against 4.5.
- muted on the selected event fill: 4.69:1 against 4.5.
- muted on focus measures 7.16:1 and text on focus 11.80:1.

## Focus

- The focused pane is filled with the focus tone from its title row to the row above the hint bar, and its title is orange.
- An unfocused pane stays on its base tone, canvas for the list and the reader and sunken for the sidebar, with a muted title.
- The cursor row of the focused pane is on the hairline tone, with the orange bar `▌` in the pane's column 0.
- The cursor row of an unfocused pane keeps its place on the raised tone without the bar, so the selection stays visible after the focus moves away.
- The hint bar follows the focused pane: list keys when the list has the focus, reader keys (`j/k Scroll`, `J/K Next/prev`) when the reader or the conversation has it.
- An open overlay such as the command palette holds the focus. No pane behind it is raised, and the overlay is the only lifted surface.
- A screen with a single pane, such as the narrow screen, keeps that pane on canvas, since there is no other pane to tell it from.

The sidebar has no figure of its own with the focus, and it follows the same rule.
When it has the focus, it fills with the focus tone and the account name POPPINS turns orange.
The active mailbox row then moves to the hairline tone with the orange bar in column 0.
The list drops to canvas, and its cursor row stays on the raised tone without the bar.

## Layout

The wide screens are 160 by 44 cells.

- The sidebar takes columns 0 to 23 (24 cells). The account name sits on row 1 and the mailboxes start on row 3, with a FOLDERS header after one blank row. The VIEWS block sits 5 rows above the bottom. Icons are in column 2, names in column 4, and unread counts are right-aligned to column 21.
- The list takes columns 24 to 79 (56 cells), directly against the sidebar.
- The reader takes columns 80 to 159 (80 cells), directly against the list. Body text starts in column 84 and is at most 74 cells wide.
- The reader reflows the body to that width. Bullets get a hanging indent, and links and blank lines stay as they are.
- The tone change between panes is the boundary. Text starts 4 cells into each pane, which keeps it away from that boundary.
- Every pane keeps 2 cells of right margin: rows, titles and right-aligned dates end 2 cells before the pane edge.
- Each pane has its title on row 1 in uppercase, orange when focused and muted otherwise, with its counter right-aligned in faint. Content starts on row 3.
- The hint bar sits on row 42, from column 2 to 2 cells before the right edge, and row 43 stays blank. It holds the mode badge pill, then key and label pairs 3 cells apart. When the bar is too long, hints are dropped from the middle, and `Space Views` stays last.

The narrow screen is 80 by 24 cells and shows the list alone across the full width, on canvas, with no sidebar and no reader.
The title row carries the account name and the unread count on the right, and the hint bar sits on row 22 with row 23 blank.
The list rows keep the same columns as on the wide screen.

## List row

Each message takes one line, with no blank line between messages.
The cursor bar is in the pane's column 0 and the unread dot in column 2.
From the left, a row holds:

1. the unread dot;
2. the sender in a 16-cell column, bold when unread, with the conversation count chip after the name;
3. 2 cells of gap;
4. the subject, in text when unread and muted when read;
5. the snippet in faint, 2 cells after the subject, shown only when at least 8 cells remain;
6. the state glyphs, right-aligned and one space apart;
7. 2 cells of gap;
8. the time, right-aligned in a 6-cell column.

The subject gets 24 cells on a row without state glyphs and 19 cells on a row with two.
A cut subject loses its trailing space or comma before the ellipsis.
The time column shows HH:MM under TODAY and YESTERDAY, the weekday under THIS WEEK and the date further back, since the group header already names the day.

Day groups get a faint uppercase header on a row of its own, with one blank row before every header but the first.
On the mail screen the list holds all 28 inbox messages on rows 4 to 39 under five day headers, with two rows to spare.
`build.py` counts them from the cell buffer and checks the subject column and the right margins on every mail screen.

## Glyphs

The icons come from the Nerd Font icon table of the fixture in [mockups/kit/fixture.py](mockups/kit/fixture.py).
Each has a fallback for a terminal without a Nerd Font, chosen from characters that JetBrains Mono, SF Mono and Menlo all carry at one cell wide.
Each item gives the Nerd Font icon, then its fallback:

- unread: octicon dot-fill, `●`.
- flagged: nf-fa-flag, `⚑`.
- answered: md reply, `↩`.
- forwarded: md forward, `↪`.
- attachment: nf-fa-paperclip, `+`.
- invitation: md calendar, `◷`.
- note open: nf-fa-sticky_note, `○`.
- note handed off: nf-fa-paper_plane, `→`.
- note done: nf-fa-check_square, `✓`.
- draft synced: nf-fa-cloud, `✓` before the word "synced".
- draft pending: nf-fa-cloud_upload, `…` before the word "pending".
- inbox: md inbox U+F0687; without a Nerd Font the icon is dropped and the name moves to column 2.
- other mailboxes and views: md send, file, email and account_multiple; without a Nerd Font they are dropped like the inbox icon.
- chip caps: U+E0B6 and U+E0B4; the fallback is a space on the chip's tone.
- conversation count: digits in a chip one tone above its row; the fallback is the digits between two spaces on that tone.
- accepted: `✓` U+2713, `v`.
- cancelled or failed: `✕` U+2715, `x`.
- an event that runs past the grid: `↓` U+2193, `v`.

The inbox uses U+F0687, the Material Design inbox tray, because the fixture's U+F0172 reads as a pair of brackets at one cell.
These characters are drawn the same way with or without a Nerd Font: the cursor bar `▌`, the fold marker `▸`, the calendar swatch `■`, the tentative edge `░`, the palette caret `▏` and the rule `─`.

## Screens

### Mail, focus in the list

![quiet, the mail view with the focus in the message list](figures/quiet-01-mail.png)

The inbox list has the focus, and the reader shows the message under the cursor.
The list sits on the focus tone with its title in orange.
The reader shows a collapsed header, the attachments as chips, the body and the quoted reply folded into one `▸ N quoted lines` line.

### Mail, focus in the reader

![quiet, the same mail view with the focus in the reader](figures/quiet-07-mail-reader.png)

The same state with the focus in the reader.
The focus tone and the orange title move to the reader, the list's cursor row drops to the raised tone without the bar, and the hint bar shows the reader keys.

### Conversation

![quiet, a conversation of five messages](figures/quiet-02-conversation.png)

The conversation of five messages across Inbox, Sent and Drafts replaces the reader and has the focus.
The selected message is expanded and the others are collapsed to one line each, with their mailbox and, for drafts, their sync state.

### Calendar

![quiet, the calendar week of 7 to 13 December](figures/quiet-03-calendar.png)

- The week grid is the focused pane and fills columns 24 to 159 on the focus tone.
- Hour labels sit in column 28. Seven day columns of 17 cells start in column 32, 1 cell apart.
- Day headers are on row 3, all-day events on row 4, and the hour grid starts on row 6. It runs from 08:00 to 23:00 at 2 rows per hour.
- An event that runs past 23:00 gets a `↓` in its bottom right corner. An overlapping event shifts 2 cells right.
- When a later event covers an event from its second row, the covered event shows its start time before its title on its first row.
- A declined event keeps its fill, takes a muted title and reads "declined" on its third line. Only a cancelled event is struck through.
- The detail card for the selected event sits at the bottom of the week pane on the hairline tone, 2 cells short of the right edge.

### Command palette

![quiet, the command palette over the mail view](figures/quiet-04-palette.png)

- The palette is 72 cells wide, with its height fitted to its content, centred over the dimmed mail view.
- It sits on the overlay tone with 3 cells of inner padding on each side, and casts a one-cell shadow in `#040A15` to the right and below.
- The shadow is a background fill, which keeps its edge crisp at any cell height.
- The matched character in each result is bold, with an accent underline.
- The palette has no footer of its own. Its keys move to the hint bar under the PALETTE badge.

### Narrow terminal

![quiet, the inbox in an 80-column terminal](figures/quiet-05-narrow.png)

At 80 by 24 cells the list is the only pane, on canvas.

## Dimmed variant

The dimmed variant is the design above plus one step of dimming in every unfocused pane, the sidebar included.

- text `#F4F1E8` becomes muted `#B4BFCE`.
- muted `#B4BFCE` becomes dim `#98A4B7`.
- link, success and the unread dot are mixed into canvas: link_dim `#5894B5` and success_dim `#72A986` at 78 percent, accent_dim `#CE580A` at 80 percent.
- faint `#7D8BA3` stays, because it is already at its 3:1 floor.
- The backgrounds do not change.

![quiet dimmed, the focus in the message list](figures/quiet-01b-mail.png)

![quiet dimmed, the focus in the reader](figures/quiet-07b-mail-reader.png)

The variant was judged worse, and the undimmed design is the one to build.
The tone step alone names the focused pane at a glance, as the two mail figures side by side show.
Dimming adds little to that signal: the shift from cream to grey reads as a change of palette more than as a lost focus.
It also costs reading.
While the cursor moves through the list, the reader is what the eye goes to, and the variant greys it out.

## Costs

- The subject column is narrow, 19 to 24 cells, so most subjects are cut. A snippet shows only beside a short subject, on 2 of the 28 rows of the mail screen.
- The sender column is 16 cells, and a count chip takes 3 to 4 of them, so long names such as "The Most Honourable Guild of Chimney Sweeps" are cut.
- The focus tone is one ladder step above canvas (1.29:1). On a terminal limited to 256 colours, or on a washed-out projector, the step can flatten, and the orange title is then the only focus signal left.
- The orange title on the focus tone measures 4.57:1, which leaves no room for a lighter focus tone.
- Faint text on the focused cursor row measures 3.02:1, at the floor for faint text.
- A whole pane changes tone each time the focus moves.
- In the calendar, a covered event keeps only its first row, with its start time and title. Its end time and place appear in the detail card when it is selected.

## Gains

- One line per message fits all 28 inbox messages of the demo fixture on one 44-row screen, with two rows to spare.
- With no frames and no gutters, the 160-column mail screen gives every column to a pane: the reader stays 80 cells wide beside a 56-cell list.
- Two signals name the focused pane: its tone and its orange title.
- State never rests on colour alone: each state has a glyph, and unread mail also has bold weight.
- The same navy ladder and the same three text tones carry over to the desktop app: a 3-pixel orange bar marks the selection, and the panes lose their borders.

## Terminal settings

The mockups use JetBrains Mono at 15 points, with Symbols Nerd Font Mono as the fallback for icons.
The extra cell height keeps one-line list rows from crowding each other without spending a blank row.
The matching Ghostty settings:

```
font-family = JetBrains Mono
font-family = Symbols Nerd Font Mono
font-size = 15
adjust-cell-height = 10%
window-padding-x = 12
window-padding-y = 12
window-padding-color = extend
background = #0C1B33
foreground = #F4F1E8
```

## A mode switch between cards and quiet

This section is a sketch.
It compares the mockup notes of the two designs, quiet's above and those of cards from the same redesign round, and no code was written for it.

The two designs share the canvas `#0C1B33`, the three text tones, the orange accent, link blue, success green and error red, with the same hex values.
Both show one line per message, keep the 24-cell sidebar and show the list alone at 80 columns.
Both fold the quoted reply into one line, draw attachments as chips and put a mode badge at the left of the hint line.

A switch between them would have to abstract these points:

- Pane shell. cards draws each pane as a rounded frame with its title and count in the top border, 1 cell between panes and 1 cell of padding inside. quiet draws no frame, fills a pane with its tone, puts the title on its own row and insets text by 4 cells. In the current code the frames come from `render_panel_shell` in `clients/tui/src/ui/widgets.rs`.
- Focus marker. cards gives the focused pane a light blue frame `#4BA3CC` and its title in a pill of that colour. quiet fills the focused pane with the focus tone and colours its title orange.
- Cursor row. cards fills the focused cursor row with `#174A68` and an orange `▎`, and an unfocused one with `#1A3358`. quiet uses hairline `#25406A` with `▌`, and raised `#142A4A` without the bar.
- Theme roles. Beyond the shared colours, cards needs card, overlay `#132B4D`, overlay rule, border, focus blue, cursor, soft, a yellow flag and ink for text on pills. quiet needs sunken, raised, focus `#162F56`, overlay `#172F52`, hairline, chip_hi and shadow. A theme keyed by role, with one table per mode, would hold both; `clients/tui/src/theme.rs` holds the palette today.
- Faint text on the cursor row. cards turns faint text muted there, because faint measures 2.75:1 on its cursor fill. quiet keeps faint, at 3.02:1.
- Screen rows. cards puts view pills on row 0, starts the cards on row 2 and puts the status line on row 43. quiet puts pane titles on row 1, content from row 3 and the hint bar on row 42, with row 43 blank.
- Pane widths at 160 columns. cards uses sidebar 24, list 64 and reader 70 cells, with body text up to 84 cells. quiet uses 24, 56 and 80, with body text up to 74.
- List columns. cards has a 2-cell marker, an 18-cell sender (16 at 80 columns), a 9-cell date and a snippet when at least 6 cells remain. quiet has a 16-cell sender, a 6-cell time and a snippet when at least 8 cells remain.
- Overlays. cards draws the palette as a square filled panel in a cleared margin of 2 columns and 1 row, without a shadow. quiet draws it on the overlay tone with a one-cell shadow.
- Calendar. cards keeps a 24-cell left column of cards (mini-month, calendars, event), a 35-cell today column, 14-cell other days and 30 minutes per row, with event tints at 24 percent over the canvas. quiet gives the week grid the full width with seven 17-cell days and 2 rows per hour, with event fills mixed into the focus tone.
- Glyph fallbacks. The two differ for some states: forwarded is `↪` in quiet and `→` in cards, invitation `◷` and `◇`, and the note states `○ → ✓` and `□ ▷ ▣`. cards also colours the flag yellow.
- Terminal settings. The recommended Ghostty padding differs, 12 in quiet and 8 in cards, and cards turns ligatures off. These live in the terminal's own configuration, outside the TUI.
