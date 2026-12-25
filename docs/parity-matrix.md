# Feature-parity matrix

Every capability the current CLI and TUI deliver, one entry per stable identifier, carried from the verified capability inventory of phase 0 of the daemon migration (ticket #0118).
The identifiers are stable: they carry into the phase checklists, the protocol fixtures, and the test names, and a retired capability keeps its identifier reserved so an older document cannot silently rebind it.

Built at `f8af44b` (the `pre-daemon` tag), from the artifacts in `docs/baselines/pre-daemon/` and from the source tree itself.
Every source anchor below was resolved against the tree; the ones that had moved are listed under [Anchor corrections](#anchor-corrections).

## How to read an entry

The heading carries the identifier and the capability.
Each entry then holds the remaining columns of the matrix:

- Classification: one value from the vocabulary below.
- Source anchor: the command, key, file, and symbol that deliver the capability today.
- Daemon surface: the methods, events, and resources the capability needs after the cutover.
- GUI location: the intended GUI surface and interaction.
- Validation: the coverage that exists today.
- Status: implementation and validation state.

The matrix is a list rather than a table because eight columns over 140 rows is unreadable in an editor; the field names are the columns.

### Classification vocabulary

- GUI parity: a user-facing capability the GUI must deliver, in milestones M1 to M4 of the [native GUI plan](../.agents/plans/native-gui.md), and M6 for desktop notifications.
- CLI automation: a machine-facing surface whose consumers are scripts, agents, and other tools.
- Diagnostics and maintenance: an operator surface for inspecting or repairing local state.
- Daemon administration: lifecycle, locking, watching, and queue operation of the daemon itself.
- Migration-only: a one-way conversion surface that disappears once every user has run it.

### Daemon surface

The method families are fixed by the plan: `state.*`, `account.*`, `mailbox.*`, `message.*`, `draft.*`, `send.*`, `sync.*`, `contact.*`, `calendar.*`, `signature.*`, `config.*`, `operation.*`, `diagnostic.*`, `daemon.*`.
Only nine method names are fixed by the plan itself: `state.bootstrap`, `state.event`, `state.resync_required`, `account.list`, `message.list`, `message.jump_to_date`, `message.filter`, `message.select_all`, and `draft.discard`.
Every other name in this document is a proposal at family level, pinned by the P2-U2 protocol fixtures and free to change until then; the commitment is the family.
A "client-side" entry needs no method at all and stays in the client process.

### GUI location

Each GUI-parity entry names `clients/desktop` and the milestone of the [native GUI plan](../.agents/plans/native-gui.md) planned to deliver it, with its ticket: M1 is #0129, which shipped the shell together with the read slices first planned for #0131, M2 to M4 are #0131, and M6 is #0132.
An entry with another classification reads `not required`, since the plan puts no GUI-parity obligation on it.
The ticket that ships an entry replaces the milestone with the surface and interaction it built.

### Validation

Each entry names the coverage that exists today.
On top of that, and not repeated per entry: every daemon-served capability gains a protocol contract test in Phase 2 or later, and every GUI-parity capability gains a GUI and an end-to-end check in the milestone that delivers it.

### Status vocabulary

- `not started`: inventoried here, no daemon or GUI work done.
- `routed (<unit>)`: the CLI surface answers from the daemon, byte-identically to the pre-daemon binary, with the unit that moved it named.
- `retired`: the capability was removed from the product; the identifier stays reserved.
- `deferred`: parity is agreed but scheduled out of the first GUI release, with the deferral recorded in the backlog.
- `GUI shipped (<milestone>, <ticket>)`: the desktop client delivers the capability, validated by the `clients/desktop` tests the entry names, which run against the Tauri layer's fixture daemon unless the entry says otherwise.

## Accounts, configuration, secrets, and signatures

### ACC-01 Interactive account setup wizard

- Classification: GUI parity
- Source anchor: `mp config init`, `src/main.rs` (`DaemonWizard`), `src/config_cmd/init.rs`
- Daemon surface: `config.get` before the first prompt; `config.probe` for each connection test and the server's mailbox list, `config.oauth2_login` with the `candidate` block for a Microsoft 365 sign-in, then `config.init` (with `replace` when the user agreed to overwrite) and one `config.set_password` per password; `state.event` once the account exists
- GUI location: clients/desktop: the Settings view's and the palette's "Add account" open the account wizard with the CLI's three presets (IMAP and SMTP, Proton Bridge, Microsoft 365 Graph), then identity, servers, a Connection step that tests the candidate through `config_probe` (the SMTP and IMAP logins with the passwords typed there, or a device-code sign-in of the candidate through `config_oauth2_login` with `candidate` and then the Graph test), a mailbox step offering the server's list with the CLI's defaults and a typed name besides, and a review that calls `config_add_account`, or `config_init` from the first-run setup screen a daemon with no config.toml shows, then stores the passwords the test used with `config_set_password` (M4, #0131; shell.md, "Account wizard" and "First run")
- Validation: `tests/daemon_admin_slice.rs` (`mp_config_init_prompts_in_the_client`, `mp_config_add_account_tests_the_login_through_the_daemon_and_writes_nothing_when_it_fails`), `tests/daemon_config.rs` (`config_probe_answers_a_refused_session_and_never_echoes_the_password`, `config_init_replaces_an_existing_config_only_when_asked`, `config_oauth2_login_takes_a_candidate_with_the_configured_refusals`), `src/config_cmd/tests.rs` (the candidate blocks through the loader, `a_server_listing_only_inbox_lets_the_other_roles_be_typed`), `crates/mp-core/src/oauth2.rs` (`the_sweep_drops_only_staged_sign_ins_past_their_age`); `clients/desktop/src/components/settings/wizard.test.tsx` (`refuses to move on without a name, with a taken one, and without the SMTP host`, `tests the logins before anything is written, shows the server's refusal, and stores the password once the account is`, `a Microsoft 365 account signs its candidate in on the Connection step, tests it, and the write promotes the sign-in`, `a wizard cancelled after a passed test writes and stores nothing`, `names a probe refused for a configured name as a taken name`, `a server that lists only INBOX still gets every role: the archive and the sent folder are typed`, `a wizard cancelled while it tests the connection sends the password to no further probe`, `shows the setup screen on a daemon with no config.toml, and its wizard tests and writes the first one`), `clients/desktop/src/app/wizard.test.ts` (`every preset's draft has only account_block's keys and no password`, `follows the CLI's presets and fallbacks`, `probes what the CLI probes, in its order, and only a password login stops the wizard`, `picks the CLI's preferred names from the server's list, each taken once, and leaves the marked roles to the server`, `a Microsoft 365 account's refused SMTP test is a warning that names SMTP AUTH, as in the CLI`, `stops before the next probe once the wizard is gone`), `clients/desktop/src-tauri/src/configuration.rs` (`every_presets_draft_serialises_to_account_block_keys_and_nothing_else`, `config_init_after_config_absent_writes_the_first_configuration`, `a_probe_tests_the_candidate_and_lists_its_mailboxes_writing_nothing`, `a_candidate_sign_in_is_staged_for_its_probes_and_promoted_by_the_write`)
- Status: routed whole since the daemon leftovers (2026-10-22): the prompts are the client's and every engine step is a daemon call, so the wizards left `CLI_ENGINE_RESIDUE`; GUI shipped (M4, #0131), with the connection test and the server mailbox pick through `config.probe` since the desktop wizard parity work, so the CLI and the desktop make the same calls
- Note: the CLI and the desktop describe an account with one `[[accounts]]` block, the `AccountDraft` the daemon's `account_block` writes, and store its password with `config.set_password` once the account exists.
  Nothing is written before the last prompt: a password the probe accepted is held in the client until `config.init` or `config.add_account` has answered, so an abandoned wizard leaves `config.toml` and the secrets backend as they were.
  A password is read masked on a terminal and as a line of stdin otherwise, so a script can answer the wizard.

### ACC-02 Add a further account to an existing configuration

- Classification: GUI parity
- Source anchor: `mp config add-account`, `src/config_cmd/init.rs`
- Daemon surface: `config.get` before the first prompt; `config.probe`, `config.oauth2_login` with a `candidate`, `config.add_account`, `config.set_password`, `state.event`
- GUI location: clients/desktop: the account wizard tests the candidate on its Connection step (`config_probe`, and `config_oauth2_login` with `candidate` for Microsoft 365) and its review calls `config_add_account` while config.toml exists, then `config_set_password`; a refusal such as a taken name stays in the wizard's alert, and the daemon's `config.changed` brings the account and its mailboxes into the sidebar (M4, #0131; shell.md, "Account wizard")
- Validation: `tests/daemon_admin_slice.rs` (`mp_config_add_account_refuses_without_a_configuration`, `mp_config_add_account_tests_the_login_through_the_daemon_and_writes_nothing_when_it_fails`); `clients/desktop/src/components/settings/wizard.test.tsx` (`tests the logins before anything is written, shows the server's refusal, and stores the password once the account is`, `shows the daemon's refusal of the write and stays open`), `clients/desktop/src/app/settings.test.ts` (`config.changed reads the updated account's mailboxes and list again, and leaves the others`), `clients/desktop/src-tauri/src/configuration.rs` (`config_add_account_appends_the_block_and_serves_a_ready_account`, `a_draft_with_a_password_or_any_unknown_key_is_refused`)
- Status: routed whole since the daemon leftovers (2026-10-22); GUI shipped (M4, #0131)
- Note: the refusal when there is no configuration to add to is the daemon's answer, rendered here; the wizard past it is `ACC-01`'s note.

### ACC-03 Show the effective configuration

- Classification: diagnostics and maintenance
- Source anchor: `mp config show`, `src/config_cmd/show.rs`
- Daemon surface: `config.get`, `account.credentials`, `signature.list`, `signature.read`
- GUI location: not required (diagnostics and maintenance); the Settings cards show the same password and token facts (`ACC-05`)
- Validation: `tests/daemon_admin_slice.rs` (`mp_config_show_matches_the_oracle`), `tests/daemon_config.rs` (`account_credentials_reports_presence_and_never_a_value`)
- Status: routed (P4-U14) for the configuration, and since the daemon leftovers (2026-10-22) for the password column and the token line
- Note: the output is redacted, and after the cutover the daemon is the only reader of the underlying `config.toml`.
  The `password = **** / (not set)` column and the `token = valid|expired|invalid|not cached` line render `account.credentials`, which answers presence and a token verdict and never a value; `config.get` stays contracted *not* to probe a secret (`tests/daemon_config.rs`), because answering "is a password stored" on every configuration read is what turns a redacted read into a secret read.
  The signature listing renders `signature.list` and `signature.read`.
  One divergence from the `pre-daemon` binary is deliberate and older than this slice: `config.get` reports the effective configuration, which `docs/daemon-protocol.md` defines as the document *after serde defaults*, so `mp config show` prints `smtp.port = 465` and `imap.port = 993` for a configuration that omits them where the oracle printed `0`.
  The `ACC-03` parity row names every port in its fixture, which takes the difference out of the comparison and leaves the row measuring what it is about.

### ACC-04 Print the configuration file path

- Classification: diagnostics and maintenance
- Source anchor: `mp config path`, `src/config_cmd/mod.rs`
- Daemon surface: client-side; the path is computed, so the command must keep running with no daemon
- GUI location: not required (diagnostics and maintenance)
- Validation: `tests/daemon_admin_slice.rs` (`mp_config_path_never_contacts_a_daemon`)
- Status: client-side, confirmed (P4-U14)
- Note: on `needs_daemon`'s no-daemon list for good, and from P4-U14 the `UNMIGRATED` control row of `tests/daemon_parity_harness.rs`: it is the only *whole command* a daemon-era binary answers in process. The startup preamble every command runs is the other in-process code path, a row of `CLI_ENGINE_RESIDUE` in `tests/architecture_boundaries.rs`; the server leg of `mp mail search` (`LST-06`) left that table when it moved onto `message.search_server` (PERSO-175).

### ACC-05 Store a password, one for both IMAP and SMTP or one of them, in the active secrets backend

- Classification: GUI parity
- Source anchor: `mp config set-password [smtp|imap] [--account] [--stdin]`, `src/main.rs`, `src/config_cmd/password.rs`; without a kind one password is stored as both (PERSO-297)
- Daemon surface: `config.set_password`, with no `kind` for one password stored as both, IMAP first, in one call; a Graph account is refused with `mp config oauth2-login`
- GUI location: clients/desktop: a password account's card in the Settings view has "Set password" (one password for both, the default), "Set SMTP password" and "Set IMAP password", which open a masked dialog whose Enter calls `config_set_password`, with a null kind for the first; the health line of a refused login offers "Set password" when `account.credentials` says `shared_password`; the value lives in the dialog's own state only and is emptied on every submit and close (M4, #0131; shell.md, "The password dialog")
- Validation: `tests/secrets_integration.rs` for the backend, `tests/daemon_admin_slice.rs` (`mp_config_set_password_reads_the_password_in_the_client`, and for `--stdin` `mp_config_set_password_stdin_stores_the_piped_line_as_is`, `mp_config_set_password_stdin_refuses_an_empty_password`, `mp_config_set_password_without_a_kind_stores_one_password_as_both`, `config_set_password_refuses_a_graph_account_with_the_sign_in_command`), `tests/daemon_config.rs` (`config_set_password_without_a_kind_stores_one_password_as_both`); `clients/desktop/src/components/settings/settings.test.tsx` (`stores one password as both the IMAP and the SMTP password by default`, `takes a masked, unremembered value in a labelled field, focused on open`, `stores the password, says so without the value, and keeps it nowhere in the model`, `clears the value when it closes, and shows a refusal with the field empty for a retry`), `clients/desktop/src-tauri/src/configuration.rs` (`a_stored_password_is_in_no_journal_no_debug_and_no_tracing_line`, `a_refused_password_names_the_account_and_never_the_value`, `a_password_without_a_kind_is_stored_as_both`)
- Status: routed (P4-U14); GUI shipped (M4, #0131); the card says whether each password is stored and a Graph account's token state, from `account_credentials` (`account.credentials`), read again after a stored password and a sign-in (`settings.test.tsx`, `says whether each password and token is stored, and reads it again once a password is stored`; `configuration.rs`, `account_credentials_say_whether_a_password_is_stored`)
- Note: secret values travel only on the local socket and never appear in logs, diagnostics, or protocol errors.

### ACC-06 OAuth2 device-code login

- Classification: GUI parity
- Source anchor: `mp config oauth2-login [--account]`, `src/config_cmd/oauth2.rs`, `src/oauth2.rs`
- Daemon surface: `config.oauth2_login` as an `operation.*` whose one `operation.progress` event, phase `device_code`, carries the verification URL and the user code; `operation.cancel` settles it `cancelled` and leaves the provider's poll running
- GUI location: clients/desktop: "Sign in" on a Graph account's card in the Settings view, and the account wizard's Microsoft 365 (Graph) preset, call `config_oauth2_login`, awaited as `oauth2_login`; the device-code dialog shows the code from that operation's progress with "Copy code" and "Open verification page", says "OAuth2 token acquired and cached for account '<name>'" once stored, and its "Cancel sign-in" and Escape call `config_oauth2_cancel` (M4, #0131; shell.md, "The device-code dialog")
- Validation: `tests/daemon_admin_slice.rs` pins the refusals and the rendering, the retired `oauth2` mode's included; `clients/desktop/src/components/settings/wizard.test.tsx` (`a Microsoft 365 account signs its candidate in on the Connection step, tests it, and the write promotes the sign-in`, `shows the code a re-bootstrap's operation status carries when the progress event was missed`, `Cancel cancels the operation and says the sign-in may still complete`), `clients/desktop/src/app/signin.test.ts` (`reads the code from its own operation's progress and settles stored`, `leaves the wizard's overlay open, and its end leaves no notice`), `clients/desktop/src-tauri/src/session.rs` (`a_device_code_reaches_only_its_awaited_sign_in_which_settles_as_oauth2_login`, `a_denied_sign_in_fails_with_the_providers_sentence`, `a_cancelled_sign_in_stays_awaited_until_its_cancelled_finish`), `clients/desktop/src-tauri/src/configuration.rs` (`a_sign_in_is_refused_with_the_daemons_sentences`); the flow against a live provider is manual
- Status: routed (P4-U14); GUI shipped (M4, #0131) against the fixture's simulated provider
- Note: the client renders the code and opens the browser as a client-side integration (`INT-04`).
  The progress payload is `{phase: "device_code", done: 0, total: null, message: "<verification_uri> <user_code>"}`, and `mp_client::format::{oauth2_start_line, oauth2_device_code_lines, oauth2_stored_line}` are the three lines a GUI reproduces.
  The IMAP, SMTP and Graph connection tests the command ran after acquiring a token are not on the routed path: they need the token the daemon now holds, and they belong to the account slice.

### ACC-07 Reset secrets, wiping the encrypted file and the OAuth token caches

- Classification: diagnostics and maintenance
- Source anchor: `mp config reset-secrets`, `src/config_cmd/reset.rs`
- Daemon surface: `config.reset_secrets`, then one `config.set_password` per re-entered credential
- GUI location: not required (diagnostics and maintenance)
- Validation: `tests/daemon_admin_slice.rs` (declined and confirmed)
- Status: routed (P4-U14)
- Note: the recovery path after a restore onto a new machine, where the machine-uid derived key no longer decrypts the file.
  The confirmation and every password prompt stay in the client; the answer names the secrets file first and then the token caches, in path order, where the pre-daemon binary walked `read_dir` unsorted.

### ACC-08 Secrets backend, keyring plus a ChaCha20-Poly1305 file keyed through HKDF from the machine uid

- Classification: daemon administration
- Source anchor: `src/secrets.rs`, `tests/secrets_integration.rs`
- Daemon surface: daemon-internal; only the daemon opens the backend after the cutover
- GUI location: not required (daemon administration)
- Validation: `tests/secrets_integration.rs`
- Status: not started

### ACC-09 Account and signature selection on every command

- Classification: GUI parity
- Source anchor: the global `-A/--account`, refused on the commands that act on no account (`refuse_account_where_meaningless`) and opening the TUI on the named account when no subcommand is given (`App::open_on_account`), and `-s/--signature` and `--no-signature` on `mp draft new`, `mp draft reply`, `mp draft forward` (`SignatureFlags`) and `mp event create` on an account without a server calendar (`ByMailFlags`), in `src/main.rs`; `crates/mp-core/src/signatures.rs`
- Daemon surface: an account parameter on every domain method, `signature.list`, `state.bootstrap`
- GUI location: clients/desktop: the sidebar lists every account, the selected one expanded, and the `ga` account picker or a mailbox chosen in the sidebar selects the active account (M1, #0129; #0147); a new draft's signature is chosen in the `cn` wizard's Signature select, filled from `signature_list` with the account's default preselected and "none" last (M3, #0131)
- Validation: `tests/cli_help_snapshot.rs` pins where each flag is offered, and `src/main.rs`'s unit tests (`the_account_selector_is_refused_where_it_names_no_account`, `the_signature_flags_are_only_on_the_draft_writers`) where each is refused; `tests/cli_tui_launch.rs` (`the_tui_refuses_an_account_dash_a_does_not_name_before_it_starts`) and `clients/tui/src/app/keys.rs` (`the_tui_opens_on_the_account_dash_a_names`) for the TUI launch; `clients/desktop/src/app/reducer.test.ts` (`keeps a choice made between a failed list_accounts and its retry`, `stays with the user's account across a later re-bootstrap`), `clients/desktop/src/components/compose/compose.test.tsx` (`has the TUI's fields, the default signature preselected, and a none option`, `none carries no signature`)
- Status: GUI shipped (M1, #0129) for the account selector and (M3, #0131) for a new draft's signature; the forward wizard has one too (`ACC-11`), and a reply carries the account's default with no choice, although `draft.reply` takes `signature` and `no_signature` as the CLI's `mp draft reply -s` uses them
- Note: the GUI equivalent is the active-account selector plus a per-composition signature choice.

### ACC-10 Signature file management

- Classification: GUI parity
- Source anchor: the TUI `cs` overlay (`clients/tui/src/app/keymap.rs`, `clients/tui/src/app/keys.rs`), `mp signature list|show|new|edit|rename|delete|default` (`routed_signature` in `src/main.rs`), `crates/mp-core/src/signatures.rs` behind the daemon's `signature.*` family (`src/daemon/methods/signature.rs`), the per-account default recorded in `state.json`
- Daemon surface: `signature.list`, `signature.read`, `signature.create`, `signature.rename`, `signature.delete`, `signature.set_default`, and the watcher's `signature.changed` and `signature.removed`; no method writes content, the editor does
- GUI location: clients/desktop: `cs` in Mail and the palette's "Manage signatures" open the Signatures dialog, which lists every signature with the account's default, previews the cursor one, and creates (`n`), renames (`r`), edits in the external editor (`e`), deletes behind a confirmation (`d`) and sets or clears the default (Enter), each one `signature.*` call (M4, #0131; the daemon leftovers, 2026-10-22; shell.md, "Signatures", rust-layer.md, "Signatures")
- Validation: `tests/daemon_draft_watch.rs` (`the_signature_methods_write_and_the_watcher_announces_every_change`, `a_deleted_signature_settles_into_signature_removed`), `tests/cli_signature.rs` (`mp_signature_manages_the_files_and_each_accounts_default_through_the_daemon`, `a_refused_signature_call_is_the_daemons_sentence_and_exit_1`), `src/tui_tests/signatures.rs` (the TUI overlay over an in-process daemon), `clients/tui/src/actions.rs` (`compose_to_contact_takes_its_signatures_from_the_daemon`, `a_signature_is_edited_at_the_path_the_daemon_names`); `clients/desktop/src/components/signatures/signatures.test.tsx` (`cs lists every signature with the account's default marked and previews the selected one`, `Enter makes the selected signature the default, and clears it when it already is`, `n asks for a name, Enter creates the signature and opens it in the editor`, `r renames from a field seeded with the name, and the default follows`, `d asks first with the file's path; n keeps it, y deletes it`, `signature.changed reads the listing and the preview again while it is open`), `clients/desktop/src/app/signatures.test.ts` (`signature.changed, signature.removed, the dialog's own change and a bootstrap make every listing stale`), `clients/desktop/src-tauri/src/signatures.rs` (`create_writes_an_empty_file_and_refuses_a_name_taken`, `rename_carries_the_default_and_moves_the_file`, `deleting_the_default_clears_it_and_publishes_signature_removed`, `set_default_sets_and_clears_the_accounts_default`)
- Status: routed in the TUI, the CLI and the desktop (the daemon leftovers and their TUI follow-up, 2026-10-22), GUI shipped (M4, #0131); another client's change reaches an open dialog or overlay through `signature.changed` and `signature.removed`
- Note: `mp signature` is the CLI's equivalent, one `signature.*` call per subcommand and `$EDITOR` on the path `signature.read` names for `edit`; `mp config show`'s listing reads `signature.list` and `signature.read` too.
  The TUI's compose wizard lists, opens and creates signatures through the same methods since the follow-up, so no client reads the signatures directory itself.
  Every signature is a file under `signatures/`: the startup migration of #0107 turned the inline-text entries of `config.toml` into files, so none is edited through a temporary copy.

### ACC-11 Signature injection into a draft

- Classification: GUI parity
- Source anchor: the quote marker helpers (`QUOTE_MARKER`, legacy `{{SIGNATURE}}`, `is_quote_marker_line`) and the signature splice in `crates/mp-core/src/draft.rs`, their use in `markdown_to_html` and `plain_text_body` in `src/send.rs`, the file and default lookup in `src/signatures.rs`
- Daemon surface: `draft.create`, `draft.reply`, `draft.forward`, and `draft.set_headers` with `splice_signature` all re-splice
- GUI location: clients/desktop: `draft_create` and `draft_forward` pass the new-draft and forward wizards' `signature` or `no_signature`, and the daemon splices it into the draft; a reply carries the account's default (M3, #0131)
- Validation: `tests/draft_integration.rs`, `tests/daemon_gui_gaps.rs` (`a_reply_and_a_forward_carry_the_signature_they_name_or_none`), plus the marker assertions in `clients/tui/src/actions.rs` unit tests; `clients/desktop/src-tauri/src/commands.rs` (`validate_preview_and_signatures_answer_from_the_files`, `a_reply_and_a_forward_carry_the_signature_chosen_or_none`), `clients/desktop/src/components/compose/compose.test.tsx` (`the forward wizard picks a signature too, and none forwards without one`)
- Status: GUI shipped (M3, #0131) for a new draft and a forward; the desktop's `ce` rewrites the recipients and never re-splices, since its recipients dialog has no signature select, where the TUI's re-splices a changed signature
- Note: editing recipients re-splices the block, which is what makes this its own capability.

### ACC-12 Multi-account operation

- Classification: GUI parity
- Source anchor: the per-command account resolution and `--all-accounts` in `src/main.rs`
- Daemon surface: `account.list`, `state.bootstrap` per account, `state.event`
- GUI location: clients/desktop (M1, #0131 read slice)
- Validation: manual
- Status: not started
- Note: account switching preserves per-account list and selection state.

## Mailbox navigation and view switching

### MBX-01 List server mailboxes

- Classification: diagnostics and maintenance
- Source anchor: `mp mailbox list`, `src/main.rs`, `src/imap_client/mod.rs`, `src/catalogue/discover.rs`
- Daemon surface: `mailbox.list_server`, whose rows carry the role and the policy the catalogue resolves (#0141)
- GUI location: not required (diagnostics and maintenance)
- Validation: manual, requires a live server; refusals and routing in `tests/daemon_sync_slice.rs`
- Status: routed (P4-U10); GUI not started
- Note: a live server call, distinct from the mailbox hierarchy the store already holds. The result carries `source` (`imap` or `graph`) because the two transports report different things about a mailbox: Graph's folder list has the item counts this listing prints and IMAP's `LIST` has the attributes and the delimiter instead.

### MBX-02 Browse and select mailboxes in the sidebar

- Classification: GUI parity
- Source anchor: TUI `j/k` and `Enter` (`clients/tui/src/app/keymap.rs:1147-1163`), `gm` (`clients/tui/src/app/keymap.rs:756`), `clients/tui/src/ui/sidebar.rs`
- Daemon surface: `state.bootstrap` mailbox summaries, `message.list_stream` on selection (#0138)
- GUI location: clients/desktop: the sidebar lists the mailboxes of the selected account and of any account expanded by a click on its header, the others collapsed to one header row with the inbox's unread count (#0147); `gm` focuses it, `j`/`k` move its cursor, and Enter or a click opens the mailbox with the cursor on its top row, as the TUI's `switch_mailbox` does (M1, #0129; PERSO-94)
- Validation: TUI golden frames under `clients/tui/src/`; `clients/desktop/src/app/reducer.test.ts` (`puts the cursor on the top row of a mailbox once its list lands`, `walks the sidebar cursor over the expanded accounts only`), `clients/desktop/src/components/sidebar/accountPicker.test.tsx` (`starts with only the selected account expanded, and a header click toggles one without selecting it`), `clients/desktop/src/keymap/keymap.test.tsx` (`the sidebar cursor moves with j and Enter opens the mailbox`), `clients/desktop/src/components/shell/a11y.test.tsx` (`marks the selected mailbox as the current page`)
- Status: GUI shipped (M1, #0129)

### MBX-03 Jump to a mailbox by digit 1 through 9

- Classification: GUI parity
- Source anchor: `clients/tui/src/app/keymap.rs:628`
- Daemon surface: client-side over the bootstrap mailbox list, then `message.list_stream`
- GUI location: clients/desktop: `1` to `9` open the selected account's nth mailbox (M1, #0129)
- Validation: TUI golden frames; `clients/desktop/src/keymap/keymap.test.tsx` (`digits jump to a mailbox of the selected account`)
- Status: GUI shipped (M1, #0129)

### MBX-04 Switch account

- Classification: GUI parity
- Source anchor: TUI `ga`, the KEYMAP row of `KeyAction::SwitchAccount` in `clients/tui/src/app/keymap.rs`, guarded by `Guard::MultiAccount` so it appears only with more than one configured account; it opens the account picker, `Overlay::Account` (#0147)
- Daemon surface: `account.list`, a second `state.bootstrap`
- GUI location: clients/desktop: `ga` and the palette's "Switch account" open the account picker, which lists every account with its inbox's unread count, the runtime state of one not serving (`opening` or `blocked`, in the TUI as well, from the bootstrap and `account.state_changed`) and a warning mark on one whose last sync failed (the TUI's row says `sync failed`); `j`/`k` move, Enter switches and opens the account's inbox, `1` to `9` switch directly, Escape and `q` cancel; a mailbox chosen in the sidebar selects the account it belongs to (M1, #0129; #0147)
- Validation: TUI golden frame `golden_account_picker` with its daemon twin, and the account picker tests in `clients/tui/src/app/keys.rs` and `clients/tui/src/ui/overlays.rs`, `a_blocked_snapshot_marks_the_account_blocked_until_a_ready_one` and `a_failed_sync_health_in_the_snapshot_marks_the_account` (`clients/tui/src/app/bootstrap.rs`), `an_account_state_change_marks_the_runtime_blocked_and_ready_clears_it` and `a_ready_after_an_opening_resync_ends_the_opening_and_recounts` (`src/tui_tests/events.rs`); `clients/desktop/src/app/reducer.test.ts` (`keeps a choice made between a failed list_accounts and its retry`, `stays with the user's account across a later re-bootstrap`, `open_account_picker opens the overlay with two accounts and is a no-op with one`), `clients/desktop/src/components/sidebar/accountPicker.test.tsx`
- Status: GUI shipped (M1, #0129; picker #0147)

### MBX-05 Switch between the Mail, Contacts, and Calendar views

- Classification: GUI parity
- Source anchor: TUI `Space m`, `Space c`, `Space a` (`clients/tui/src/app/keymap.rs:947-986`), whose leader the hint bar names at its right end as `Space Views` (`view_hint`, `clients/tui/src/ui/status.rs`)
- Daemon surface: client-side; the view switch reads data already bootstrapped
- GUI location: clients/desktop: `Space m`, `Space c` and `Space a`, the sidebar's Contacts, Calendar and Settings entries and the palette's "Switch to Mail view", "Switch to Contacts view", "Switch to Calendar view" and "Open settings" switch between Mail and the full-pane views, which keep the selection, the marks and the outbox view; Settings is a fourth view with no key (M4, #0131; shell.md, "Views")
- Validation: TUI golden frames; `clients/desktop/src/keymap/keymap.test.tsx` (`Space c, Space a and Space m switch the view, and Escape comes back to Mail`, `a view's own key runs before any prefix arms, and the prefix arms again in Mail`), `clients/desktop/src/app/reducer.test.ts` (`switches to a view and back keeping the selection and the marks, with focus on the view's pane`), `clients/desktop/src/components/shell/a11y.test.tsx` (`makes the views sidebar buttons, one of them or a mailbox the current page, and names each view's region`)
- Status: GUI shipped (M4, #0131)

### MBX-06 Cycle pane focus and zoom the focused pane

- Classification: GUI parity
- Source anchor: TUI `Tab` (`clients/tui/src/app/keymap.rs:636`), `Shift+Tab` (`clients/tui/src/app/keymap.rs:644`), `z` (`clients/tui/src/app/keymap.rs:685`), `Enter` in the MESSAGE section (`KeyAction::FocusBody`), which moves the keyboard from the list or the headers into the body pane as the desktop's Enter on a row focuses the reader (PERSO-92), and the `g` pane jumps `gm`, `gl` and `gr` (`KeyAction::GoMailbox`, `GoList`, `GoReader`)
- Daemon surface: client-side
- GUI location: clients/desktop: `Tab` and `Shift+Tab` cycle sidebar, list and reader from the pane the model holds as focused, `gm` focuses the sidebar, `gl` the list, and `gr` or the palette's "Go to reader (body)" the reader, the TUI's three `g` pane jumps, and `z` zooms the focused list or reader; the focused pane carries `data-focused="true"`, drawn as a 1px `ring` line inside its edge, square where it meets the neighbouring pane (M1, #0129; PERSO-95; shell.md, "Focus order")
- Validation: TUI golden frames, `clients/tui/src/app/keys.rs` (`enter_on_a_received_row_focuses_the_body_pane`, `enter_in_the_headers_and_body_panes_stays_on_the_body`, `g_prefix_jumps_to_the_reader_the_list_and_the_sidebar`, `gr_in_a_narrow_terminal_zooms_the_body_pane`); `clients/desktop/src/keymap/keymap.test.tsx` (`Tab and Shift+Tab cycle focus through sidebar, list and reader`, `marks the pane holding the focus with data-focused, and gr or the palette's Go to reader focus the reader`, `gl focuses the message list from the sidebar and the reader, as the TUI's gl`), `clients/desktop/src/components/shell/layout.test.tsx` (`places the panes where index.css squares the focus ring's shared corners`), `clients/desktop/src/app/reducer.test.ts` (`cycles focus through sidebar, list and reader and walks back through history`, `focus_reader focuses the reader from any pane, brings Mail back from a view, and cycles on from there`); zoom: `keymap.test.tsx` (`z zooms the focused list pane, hiding the reader`), `clients/desktop/src/components/reader/readerMode.test.tsx` (`z zooms the reader in text mode, and j scrolls the reader's container`)
- Status: GUI shipped (M1, #0129)
- Note: purely presentation state, so it never enters the canonical snapshot.

### MBX-07 Mailbox roles, slugs, sidebar labels, unread counts, and outbox badges

- Classification: GUI parity
- Source anchor: `clients/tui/src/ui/sidebar.rs` over the store's mailbox rows
- Daemon surface: `state.bootstrap`, then `state.event` for count changes
- GUI location: clients/desktop: the sidebar shows each mailbox's label and unread count, and the account's outbox line while a send is queued or failed (M1, #0129); the outbox line counts queued, failed and partly delivered rows from the outbox listing, moves on an `outbox:<account>` invalidation without a bootstrap, and is a button that opens the account's outbox (M3, #0131)
- Validation: TUI golden frames; `clients/desktop/src-tauri/src/commands.rs` (`mailboxes_carry_kind_and_totals`), `clients/desktop/src-tauri/src/fixture.rs` (`counts_are_computed_from_the_rows`), `clients/desktop/src/app/reducer.test.ts` (`marks the list and the counts stale on an invalidation of the selected mailbox`), `clients/desktop/src/components/outbox/outbox.test.tsx` (`opens from the sidebar line, which shows what waits, and lists the row with its notes`, `an invalidation refreshes the sidebar line without a bootstrap`)
- Status: GUI shipped (M1, #0129), and the outbox line's count and link (M3, #0131)
- Note: delivered through the bootstrap snapshot rather than a query.

### MBX-08 Every server folder in the sidebar, and a picker to open one by name

- Classification: GUI parity
- Source anchor: the daemon's mailbox catalogue (`src/catalogue/`, #0141); TUI `gf` (`clients/tui/src/app/keymap.rs`, `open_folder_picker` in `clients/tui/src/app/keys.rs`)
- Daemon surface: `mailbox.list` and the bootstrap's `mailboxes` rows with `server` and `policy`; a re-seeded hierarchy announced by `state.invalidate` and `state.remove` of `mailbox:<account>/<slug>`
- GUI location: clients/desktop: the sidebar lists every folder the daemon does not ignore, with trash and junk icons; `gf` and the palette's "Go to mailbox (fuzzy picker)" open `FolderPicker`, which filters by label or server name and opens the mailbox; the account totals count `sync` mailboxes only (#0141)
- Validation: `src/catalogue/tests.rs`, `src/daemon/methods/mailbox.rs` (`mailbox_list_serves_every_listed_folder_with_its_policy`), `src/daemon/runtime/publish.rs` (`a_new_folder_reseeds_the_account_and_is_announced`), `clients/tui/src/app/keys.rs` (`the_folder_picker_opens_any_mailbox_by_name`), `clients/tui/src/app/bootstrap.rs` (`a_recount_adopts_the_folders_a_tick_discovered`), `clients/desktop/src/components/sidebar/folderPicker.test.tsx`, `clients/desktop/src-tauri/src/commands.rs` (`account_totals_leave_counts_only_folders_out`)
- Status: GUI shipped (#0141)
- Note: the TUI adopts a changed hierarchy from the `mailbox.list` its recount reads, so a folder created on the server reaches the sidebar at the next full tick.

## Listing, filtering, and search

### LST-01 List received messages offline, grouped by mailbox

- Classification: GUI parity
- Source anchor: `mp mail list [--mailbox] [-n]`, `src/main.rs`, `list_mailbox` (`src/store/read.rs:178`)
- Daemon surface: `message.list`, one call per listed mailbox
- GUI location: clients/desktop: the list pane shows the selected mailbox, the Drafts mailbox as the draft listing, and reads it again on a `state.invalidate` (M1, #0129)
- Validation: `tests/cli_read_surface_integration.rs`, `tests/daemon_read_slice.rs`; `clients/desktop/src/app/events.test.tsx` (`refetches the shown list when its mailbox is invalidated`), `clients/desktop/src-tauri/src/commands.rs` (`the_drafts_mailbox_branches_to_the_draft_listing`), `clients/desktop/src-tauri/src/fixture.rs` (`listing_rows_decode_as_protocol_rows`)
- Status: routed (P4-U4); GUI shipped (M1, #0129)
- Note: the mailbox argument accepts a role, a slug, the sidebar label or the server name, and the default lists every mailbox of the account. The name is resolved against the daemon's `mailbox.list`, so every folder the server lists is reachable (#0141) and an unknown one is refused in the words it has always been refused in.
  The server Drafts folder is never a received mailbox in either client: `mailbox.list` serves only the local Drafts view for it, since the drafts mirror reads the folder and shows its drafts there (#0143, `mailbox_list_never_serves_the_server_drafts_folder` in `src/daemon/methods/mailbox.rs`, `the_server_drafts_folder_is_the_mirrors_and_never_a_received_mailbox` in `src/catalogue/tests.rs`); the TUI's sidebar and the desktop's render those rows and add none.

### LST-02 Navigate a list with per-item movement, top and bottom jumps, and half-page scrolling

- Classification: GUI parity
- Source anchor: TUI `j/k`, `gg/G`, `Ctrl+d`, `Ctrl+u` in the EMAIL LIST and BODY keymap sections (`clients/tui/src/app/keymap.rs`)
- Daemon surface: client-side over the list `message.list_stream` returned
- GUI location: clients/desktop: `j`/`k` and the arrows, `gg`/`G`, `Ctrl+d`/`Ctrl+u` in the list, the reader following the selection (M1, #0129); the same keys on the reader scroll the body, inside the HTML frame through its bridge (PERSO-81)
- Validation: TUI golden frames; `clients/desktop/src/keymap/keymap.test.tsx` (`j and k move the selection in the list and the reader follows`, and the block `the reader frame's keys (PERSO-81)`), with no desktop test of the list's jumps or half-page keys
- Status: GUI shipped (M1, #0129)

### LST-03 Jump to a date in the list

- Classification: GUI parity
- Source anchor: TUI `gt` (`clients/tui/src/app/keymap.rs:1276`), `clients/tui/src/app/jump_date.rs`
- Daemon surface: client-side while the list is whole; `message.jump_to_date` if paging lands
- GUI location: clients/desktop (M1, #0131 read slice)
- Validation: unit tests in `clients/tui/src/app/jump_date.rs`
- Status: not started
- Note: accepts relative expressions such as "last week" alongside absolute dates.

### LST-04 Filter the current list by metadata

- Classification: GUI parity
- Source anchor: TUI `fm` (`clients/tui/src/app/keymap.rs:1020`)
- Daemon surface: client-side while the list is whole; `message.filter` if paging lands
- GUI location: clients/desktop: `/`, `fm` and the palette focus the list header's field, which filters the shown list as it is typed; Enter keeps the filter and moves to the filtered list, Escape clears it, as in the TUI (M1, #0131 read slice; PERSO-274)
- Validation: TUI golden frames; `clients/desktop/src/components/search/search.test.tsx` (`Enter keeps the filter and hands the keys to the filtered list, whose rows j and ArrowDown walk`, `Enter keeps a cursor row the filter still shows`)
- Status: GUI shipped as a client-side filter (PERSO-274); `message.filter` not started

### LST-05 Toggle a flagged-only filter

- Classification: GUI parity
- Source anchor: TUI `fF` (`clients/tui/src/app/keymap.rs:1393`)
- Daemon surface: client-side while the list is whole; `message.filter` if paging lands
- GUI location: clients/desktop (M1, #0131 read slice)
- Validation: TUI golden frames
- Status: not started

### LST-06 Search with one query grammar across every backend

- Classification: GUI parity
- Source anchor: `mp mail search [query] [--mailbox] [field flags] [-n] [--sort] [--full]`, `SEARCH_LONG_ABOUT` (`src/main.rs:49`), `src/search.rs`, `src/imap_client/search.rs`
- Daemon surface: `message.search` (`--local`); `message.search_server`, a durable `operation.*` streaming hits, for the server leg
- GUI location: clients/desktop (M1, #0131 read slice)
- Validation: unit tests in `src/search.rs`, `tests/cli_help_snapshot.rs` for the grammar's help text; `src/server_search.rs` (`every_mailbox_is_asked_for_the_whole_limit_and_only_the_survivors_download`, `the_newest_stubs_across_mailboxes_survive_the_cut`, `a_mailbox_holding_more_than_it_listed_cuts_the_answer`, `a_refused_mailbox_and_a_dropped_hit_leave_the_rest_alone`, `a_search_across_every_folder_lands_each_hit_under_its_folder`, `a_hit_the_second_pass_cannot_download_is_reported_not_dropped`, `the_oldest_stubs_survive_an_oldest_first_cut`, `an_oldest_first_search_asks_each_mailbox_for_its_oldest`), `src/daemon/methods/message_server.rs` (`a_target_is_a_configured_mailbox_or_any_server_folder`, `graph_searches_every_folder_at_once_when_no_mailbox_is_named`, `the_first_pass_filters_before_the_limit_is_spent`, `the_settle_orders_the_streamed_hits_by_date`, `the_order_param_defaults_to_newest_and_refuses_an_unknown_one`), `src/graph.rs` (`a_hit_folder_is_labelled_by_its_mailbox_else_its_display_name`, `a_throttled_search_hit_is_asked_again_and_lands`, `a_hit_that_never_comes_back_is_missing_with_why`), `src/read_cmd.rs` (`a_failed_mailbox_is_reported_after_the_answer`, `the_store_coverage_warning_and_the_cut_come_from_the_settle`, `the_cut_line_names_the_hits_listed_not_the_limit`), `tests/daemon_server_leg_slice.rs`
- Status: routed (PERSO-175): `mp mail search` without `--local` is a client of `message.search_server`, the call the TUI overlay and the desktop search bar make
- Note: `--limit` is the number of hits the whole search answers with: the daemon asks every mailbox for its newest `limit` matches as stubs (UID or Graph id, `Date`, `Message-ID`), or its oldest under `--sort oldest`, merges them in that order, cuts to `limit` and downloads only the survivors. `--sort` is the `order` param (PERSO-273), newest by default; a server gives no score, so `relevance` lists newest first, and the hits are listed in the settle's `hit_order`, the one order every client shows. On Graph a search that names no mailbox is one query across every folder, each hit listed under its configured mailbox or its folder's display name. A survivor that could not be downloaded is a failure line, not a silent gap. The settle's `truncated` and `capped` (Microsoft Graph's 1000-result `$search` cap) feed `--json`'s `truncated`, the "raise -n" line and the cap line. The three behaviours that kept the leg in process were settled with Sylvain on 2026-10-22: a mailbox the server refuses is printed as `Search in <mailbox> failed` after the results, from the settle's `unreachable` (when every mailbox refuses and the store answers none, the operation fails naming them and `mp mail search` exits 1, PERSO-214); `--mailbox` names a configured mailbox or any folder the server lists; and the plain-IMAP `has:attachment` stderr warning, result-header note and JSON fields read the settle's `local_terms`. A mailbox whose server answers `NO [BADCHARSET]` to a non-ASCII value is searched in the local store instead, named with why in the settle's `local_mailboxes`, the result-header note, a stderr sentence and `--json` (PERSO-214).
- Note: the grammar covers `from:`, `to:`, `cc:`, `subject:`, `body:`, `filename:`, `has:attachment`, `before:`, `after:` with `since:` as an alias, quoted phrases, `OR` groups, `in:`, and `message-id:`; `filename:` resolves only on Gmail, Exchange, or the local index.

### LST-07 Search the local ranked full-text index across every synced mailbox

- Classification: GUI parity
- Source anchor: `mp mail search --local`, `src/store/search.rs`, `tests/store_search_integration.rs`
- Daemon surface: `message.search`, whose params mirror the command's flags and whose hits come back in the `order` asked for (PERSO-273): newest first by default, oldest first, or by bm25 rank under `relevance`, the SQL's order, so the limit keeps the right rows; a term of three characters or more matches any part of a word whatever the case, a shorter one the beginning of a word (PERSO-276)
- GUI location: clients/desktop: Cmd+Enter or Ctrl+Enter in the list header's field, or the palette's "Search the store", searches the selected account's store (PERSO-274), and each hit carries its mailbox as a badge (M1, #0129); a query the store's index cannot answer (recipient and message-id terms, an OR group with a date or attachment term, or one mixing a filename with another term), which `message.search` refuses as `-32602`, runs on the server instead, scoped to its `in:` mailbox, with a notice saying why, and a failed search's status wraps rather than cutting the daemon's sentence (PERSO-115); the hits come newest first, and the results header's order button, `S` and the palette's "Order search results: ..." entries run the search again oldest first or best match first, the button naming the order the daemon echoed (PERSO-273; shell.md, "The order of the results")
- Validation: `tests/store_search_integration.rs`, `tests/daemon_read_slice.rs`; `clients/desktop/src/components/search/search.test.tsx` (`runs search_local on Cmd+Enter and lists the hits with their mailbox`, `Ctrl+Enter searches the store as Cmd+Enter does, and Shift+Enter the server`, `the palette's Search the store runs the typed text`, `opens a hit from another mailbox in the reader`, `a to: query typed in the field goes to the server, which can answer it (PERSO-115)`, `a rerouted query keeps its in: mailbox, so the server searches only that one`, `a refusal reads whole: the status wraps instead of cutting the daemon's sentence`, and the "the order of the results (PERSO-273)" block), `clients/desktop/src/app/search.test.ts` ("a header query the store cannot answer"), `clients/desktop/src-tauri/src/commands.rs` (`local_search_flattens_the_row_beside_the_mailbox`, `a_recipient_query_is_refused_by_the_local_search`), `clients/tui/src/commands.rs` (`the_local_pass_names_the_echoed_order_and_an_older_daemons_as_relevance`)
- Status: routed (P4-U4); GUI shipped (M1, #0129)
- Note: `--body` is `body_query` on the wire, because `body` is already the `--full` switch; the client sends what the user typed and the daemon builds the query with `search::from_cli`, so one parser still serves every backend.

### LST-08 Merged search in the TUI

- Classification: GUI parity
- Source anchor: TUI `ff` (`clients/tui/src/app/keymap.rs:765`), `Action::ServerSearch` (`clients/tui/src/app/types.rs:2224`), `S` in its results (`cycle_search_order`, `clients/tui/src/app/keys.rs`)
- Daemon surface: `message.search` local first, then `message.search_server` as a durable `operation.*` streaming hits on `state.event`
- GUI location: clients/desktop: Shift+Enter, the header's server button and the palette's "Search server" run the server leg, which keeps the hits of a finished local search and excludes their Message-IDs; hits stream in until the settle, and Cancel or leaving the search cancels it (M1, #0129). `ff`, the palette's "Search all mail" and the header's form button open the TUI overlay's form (#0086b) as a dialog: Search In (Current Mailbox or Current Account), From, To, Subject, Keywords, After, Before, the attachment toggle and the Advanced line that greys the rest, with Tab, Space, Enter and Escape as in the TUI; `search_query` builds the query with `mp-core`'s parser, the store answers first when its index can, then the server leg runs over the same scope, and the results fill the list pane (PERSO-115; shell.md, "The Server Search form")
- Validation: TUI golden frames; `the_local_pass_finds_the_row_the_index_holds` (`src/tui_tests/commands.rs`); `s_in_the_results_cycles_the_order_and_runs_the_search_again_in_it` (`src/tui_tests/actions.rs`); `clients/tui/src/bg.rs` (`newest_first_puts_each_server_hit_at_its_date_among_the_local_hits`, `best_match_first_lists_the_server_hits_in_hit_order_after_the_local_pass`, `an_older_daemons_settle_keeps_the_arrival_order_and_the_cursor`); `crates/mp-protocol/src/listing.rs` (`newest_first_merges_the_server_hits_into_the_local_ones_by_date` and its neighbours); `clients/desktop/src/components/search/search.test.tsx` (the "server search", "the Server Search form (PERSO-115)" and "the order of the results (PERSO-273)" blocks), `clients/desktop/src/app/search.test.ts`, `clients/desktop/src/keymap/keymap.test.tsx` (`ff opens the Server Search form, the TUI's Search all mail, and the help and palette name it`), `clients/desktop/src-tauri/src/fixture.rs` (`a_server_search_streams_hits_and_finishes`), `clients/desktop/src-tauri/src/commands.rs` (`a_server_search_is_awaited_until_cancelled`, `the_search_form_builds_the_query_the_tui_builds`, `a_recipient_term_is_not_one_the_store_can_answer`)
- Status: routed (P5-U6 local, P5-U10c-I1 server); GUI shipped (M1, #0129), the form (PERSO-115)
- Note: `message.search_server`, deliberately not `message.list_server`, which P4-U10 had given to `mp fetch`'s one-mailbox query, retired with it on 2026-10-22. The TUI's background thread is gone: the overlay adds each hit as its `message.server_hit` event arrives, matched by operation id because a fast retype leaves two searches in flight.
  Deduplication is by Message-ID and it is the daemon's: the client sends the Message-IDs the local pass is showing as `exclude_message_ids` and the settle counts them in `deduplicated`, so a message found twice appears once and the count is a fact any client reproduces.
  The local pass is `message.search` with `body: true` since P5-U6.
  The overlay holds a parsed query and the method takes what a user typed, so the query is rendered back into the grammar (`search::to_query_string`) rather than sent as an engine enum.
  A mailbox the server refuses lands in `unreachable` and does not fail the search; `LST-06`'s CLI leg runs on the same call since PERSO-175.
- Note: the order of the hits (PERSO-273) is the daemon's in both clients: both passes send `order`, newest first by default; the local pass's hits keep the store's order, and the server's take the settle's `hit_order` once it lands. Under newest and oldest first, when both passes echoed that order, the two runs are one list: each server hit goes in at its date as it streams, and the settle merges the two runs on `date_sort` with the daemon's comparator, a tie to the local hit (`ServerSearchSettled::arrange_after`, mirrored as `arrangeAfter` in `clients/desktop/src/app/search.ts`), so a server-only hit, usually today's unsynced mail, is not listed under fifty older local ones. Under best match first the server's hits are appended as they stream and follow the local pass's. `S` in the TUI overlay's results and in the desktop's results cycles newest, oldest and best match first and runs the last search again in it; the TUI names the order in its status line and its list key hints, the desktop in its results header's order button, which runs the same cycle, and its palette sets each order by name. Both name the order the daemon echoed for each pass that listed hits rather than the one asked for, so a daemon from before PERSO-273, which echoes none and ranks, reads as best match first; a date merge reads plainly "newest first" or "oldest first", and a best-match search reads "best match first, then the server's newest first", since a server gives no score.
- Note: the desktop form differs from the overlay in two places. Its results are the list pane's rather than a pane of the dialog, so a hit's keys are `LST-09`'s list keys and the TUI's headers and body panes are the reader; and Search In stays live while the Advanced line greys the other fields, since the TUI still applies the scope to an Advanced query it greys. The desktop's `search_query` repeats the TUI's `SearchForm::build_query` over `mp-core`, since no crate under `crates/` holds the form's lowering yet.

### LST-09 Act on a search result without leaving the overlay

- Classification: GUI parity
- Source anchor: the SERVER SEARCH keymap section (`clients/tui/src/app/keymap.rs`): `Enter`, `e`, `y`, `f`, `r`, `R`, `w`, `cF`, `te`, `a`, `b`, `o`, `O`, and `S`, the order of the results (`LST-08`, PERSO-273)
- Daemon surface: `message.get`, `message.attachments`, `message.materialise_html`, `message.materialise_attachment`, `message.materialise_eml`, `message.fetch`, `message.archive`, `draft.reply`, `draft.forward`
- GUI location: clients/desktop (M1 for open and copy, #0129); archive is `a` on a result with a local row, which asks first like a list row and takes the hit out of the results (M2, #0131); a hit is a list row, so `r`, `ca` and `cf` reply and forward (a server-only hit's reply through `draft_from_message`, its forward through the wizard and `draft_forward` with the hit as its source, as the overlay's `w`, PERSO-155), `tb`, `to` and `ts` stand for the overlay's `b`, `o` and `O`, a server-only hit's parts read from the server's copy through the daemon's hit address, `cF` and `te` and the hit's Forward as attachment and Export .eml buttons are the overlay's own `cF` and `te` (PERSO-174), and `F` or the reader's Fetch button fetches a server-only hit into the store and opens its row (M3, #0131; shell.md, "Compose", and reader.md, "Drafts and server-only hits")
- Validation: TUI golden frames; `src/tui_tests/actions_store.rs` (`a_server_only_hits_attachments_and_view_come_from_the_daemon`, `the_search_overlays_forward_opens_the_wizard_and_cancel_returns_to_it`, `the_search_overlays_e_on_a_hit_says_how_it_went_on_the_overlays_line`, `the_search_overlays_o_on_a_hit_without_attachments_says_so_on_the_overlays_line`), `clients/tui/src/block_tests.rs` (`b_in_the_search_results_blocks_a_hit_in_the_store`), `src/tui_tests/actions.rs` (`an_account_wide_search_sends_the_desktops_request`), `tests/daemon_eml_export.rs` (`a_server_search_hit_is_read_and_materialised_through_its_message_id`); the desktop's archive of a hit runs the list's path (`actionTargets` over the results), with no search-specific test; `clients/desktop/src/keymap/keymap.test.tsx` (`on a server-only hit, r and ca build the draft from the hit's own headers, and cf and cF ask for the recipients first (PERSO-155)`, `on a server-only hit, e, to and ts read the server's copy through the hit's address, with no fetch first (PERSO-155)`), `clients/desktop/src-tauri/src/attachments.rs` (`a_server_only_hits_parts_are_listed_opened_and_saved`), `clients/desktop/src/components/reader/reader.test.tsx` (`F fetches it into the store, then the reader opens the row and a second F says it is there`, `the Fetch button fetches, and a refusal lands in the activity area`, `opens the hit's own markup in the browser, and one with none has no button`), `clients/desktop/src-tauri/src/commands.rs` (`fetch_ingests_a_server_only_message_once_and_then_says_it_is_present`)
- Status: routed (P5-U6, completed by P5-U10c-I1); GUI shipped (M2, #0131) for archive, and (M3, #0131) for reply, reply-all, forward, fetch, the browser rendition and attachments; the rest not started
- Note: a server-only hit has no row to archive or to put the list cursor on, so `a` and the TUI's Enter say to fetch it first; every other key reads it through the daemon's `hit: {message_id, mailbox}` address, `message.get`, `message.attachments`, `message.materialise_attachment`, `message.materialise_markdown`, `message.materialise_eml` and `draft.forward`, which answer from the server's copy without ingesting it (PERSO-155).
  An account-wide search names no mailbox in all three clients, so the daemon runs its own account-wide search, one query across every folder on Graph (PERSO-155).
  Its `.eml` needs no fetch: `cF` and `te` (PERSO-174) address it as `f` does, `{message_id, mailbox}`, through `draft.forward`'s hit source and `message.materialise_eml`'s `hit`, and the daemon downloads the server's raw copy without ingesting it, so the hit stays a hit.
  Since #0141 a hit from any folder the server lists is fetchable, stored under that folder's own key whatever its policy (`a_hit_from_any_server_folder_is_fetchable` in `src/daemon/methods/message_server.rs`).
  The desktop fetches with `F`, because `f` is the find family's prefix there (`fm`, `ff`), and replies to all with `ca` rather than the overlay's `R`.
- Note: the overlay's reply, forward, archive, browser rendition and attachment keys are daemon methods since P5-U6; `f` and the three rendition keys joined them in P5-U10c-I1.
  `f` is `message.fetch` `{account, mailbox, message_id}`, a durable operation that is idempotent over a message the store already holds: it answers with that row and `already_present: true` and opens no session, so the overlay keeps its "Already in the local store" line by branching on a boolean rather than matching a refusal.
  `e` and `y` are `RD-06`'s `message.materialise_markdown`.
- Note: the overlay clears the screen beneath it and paints only its own status line, so every key that stays in the overlay says its outcome there through `App::set_visible_status`, which also logs it to the activity log (PERSO-216).
  That covers `b`'s lines, `e`'s "Open failed" and "Returned from the read-only copy", the draft lines of `r`, `R`, `w` and `cF` ("Reply draft ready", "Forward failed", "Edit failed"), the wizard's "Compose cancelled" on the way back, `o`'s "No attachments" and "Opened", and `B`'s block summary.
  Tests pin `b` (`the_search_overlays_b_on_a_hit_without_html_says_so_on_the_overlays_line`), `e` (`the_search_overlays_e_on_a_hit_says_how_it_went_on_the_overlays_line`), the cancel of `w` and `cF` (`the_search_overlays_forward_opens_the_wizard_and_cancel_returns_to_it`), `o`'s "No attachments" (`the_search_overlays_o_on_a_hit_without_attachments_says_so_on_the_overlays_line`) and `B` (`b_in_the_search_results_blocks_a_hit_in_the_store` in `clients/tui/src/block_tests.rs`).
  The draft lines of `r`, `R` and a submitted `w` or `cF`, and `o`'s "Opened", have no test: they run inside `handle_action`, which takes the crossterm terminal no test builds.

### LST-10 Show the conversation a message belongs to

- Classification: GUI parity
- Source anchor: TUI `tt` (`clients/tui/src/app/keymap.rs:1073`), the thread overlay in `clients/tui/src/ui/overlays.rs`
- Daemon surface: `message.thread`
- GUI location: clients/desktop (M1, #0131 read slice)
- Validation: TUI golden frames, `tests/daemon_thread_slice.rs`
- Status: routed (P5-U10d-I); GUI not started
- Note: `open_thread_overlay` asked `message.thread` on the session the `App` holds since P5-U10d-I, where it opened the store, read the row and folded `read::thread_messages` over it; it was the last read in `clients/tui/src/app/` that no method answered.
  The method takes `message.get`'s address and answers `{account, thread_id, subject, messages}`, the rows oldest first and one per `Message-ID`; a thread row carries the `mailbox` its copy lives in, which a listing row does not, because a conversation crosses mailboxes and the overlay's `Enter` switches to the one it opens.
  A message with no relatives answers with itself alone, and the client keeps its "No related emails for this message in the store" line by branching on the length.

### LST-14 List a mailbox one row per conversation

- Classification: GUI parity
- Source anchor: the TUI's conversation list (#0142): `list_mailbox` and the header and member rows in `clients/tui/src/queries.rs` and `clients/tui/src/ui/list.rs`, `l` / `h` (`ExpandConversation`, `CollapseConversation`) and `tc` (`ToggleConversationMode`) in `clients/tui/src/app/keymap.rs`, the per-account choice in `tui.json` (`clients/tui/src/prefs.rs`)
- Daemon surface: `message.list_conversations` (streamed on `message.conversations`, the transport of `message.list_stream`), `message.thread` with `prefer_mailbox` and `include_drafts` for an expansion, the per-message mutations for an action on a row; both clients require `message.list_conversations` at the handshake
- GUI location: clients/desktop: `ConversationRow` and `ConversationMemberRow` in the list pane, `Enter`, `l` and `h` from the generated `keymap.json`, `tc` and its palette entry, and a "Conversation view" switch on each account's Settings card, stored in `prefs.flatListAccounts` (#0142; shell.md, "Model" and "Settings")
- Validation: `tests/daemon_conversations.rs` (`streamed_conversations_equal_the_fold_of_the_listing_and_the_thread`, `an_inbox_message_its_two_sent_replies_and_a_draft_are_one_conversation`, `a_note_to_self_in_the_inbox_is_the_users_own`, `a_sent_copy_from_another_address_is_the_users_own`), `tests/daemon_conversations_cap.rs` (`no_conversation_frame_passes_the_budget_on_the_large_mailbox`), `src/tui_tests/conversations.rs` (golden frames `golden_conversation_collapsed` and `golden_conversation_expanded`, `actions_on_a_collapsed_row_reach_its_members_here`, `deltas_restream_the_list_coalesced`, `tc_and_the_palette_switch_the_list_and_tui_json_remembers_it`, `the_users_own_members_read_me_with_a_tinted_label`, `a_wide_member_puts_its_sender_under_contact_and_its_mailbox_under_subject`, `an_expanded_conversation_reads_as_one_block_with_a_visible_end`), `clients/tui/src/prefs.rs` (the `tui.json` round trip and its malformed-file fallback), `clients/desktop/src/app/conversations.test.ts`, `clients/desktop/src/components/list/conversations.test.tsx` (the "conversation view setting" suite: `tc` and a restart; `tells the user's own members apart: a tinted mailbox chip and Me, with the address it went out from`, `draws an expanded conversation as one block: a tinted header, indented members on a lighter tint, a rule after the last`), `clients/desktop/src/components/settings/settings.test.tsx` (`shows each account's choice and flips it, stored with the prefs`), `clients/desktop/src-tauri/src/commands.rs` (`conversation_mode_lists_and_expands_the_canned_thread`)
- Status: routed (#0142 steps 2 and 3); TUI and GUI shipped (#0142 steps 4 to 6), on by default for every account the client's stored list does not name
- Note: `LST-10` stays the `T` overlay of one conversation; this row is the listing that groups a whole mailbox, and the Drafts mailbox stays the flat `draft.list` in both clients.
  The choice is presentation and stays in each client, `tui.json` beside config.toml for the TUI and localStorage for the desktop, so the two may disagree for one account as their themes may.
  The conversations are the threads ingest assigns, by `In-Reply-To` and `References` first and by the server's conversation id second: Graph's `conversationId` (PERSO-147) and, on an IMAP server that offers `X-GM-EXT-1`, Gmail's `X-GM-THRID` (PERSO-211); rows stored before either are re-threaded by their account's sync: a Graph row once, a Gmail row by the next pass over its mailbox, and once more, after its message is downloaded again, if that pass asked by a UID that no longer named the message (architecture.md, "Threading").
  On an IMAP server that is not Gmail, a reply sent before PERSO-137 roots its own conversation, and so does a parent stored after a reply that names it in `References` alone; a parent stored after a reply whose `In-Reply-To` names it gathers that reply (PERSO-363).

### LST-11 Legacy server fetch with inline filters

- Classification: diagnostics and maintenance
- Source anchor: `mp fetch [--from --to --cc --subject --body --since --before -n --full --mailbox]`, removed from `src/main.rs`
- Daemon surface: none; `message.list_server` was retired with it
- GUI location: not required
- Validation: `tests/daemon_sync_slice.rs` (`mp_fetch_is_retired`), `tests/daemon_server_leg_slice.rs` (`the_daemon_advertises_both_server_leg_methods`), `tests/cli_help_snapshot.rs`
- Status: retired (2026-10-22)
- Note: a duplicate of `mp mail search --mailbox <name>` with the same filters (`--from`, `--to`, `--cc`, `--subject`, `--body`, `--after`/`--before`, `-n`, `--full`), which runs on `message.search_server` (`LST-06`); Sylvain decided its retirement on 2026-10-22 (`ANO-3`). `mp fetch` with an argument now fails as an unknown argument, and `mp fetch` alone is read as a draft selector, the dry run every bare word is.

### LST-12 Dump message envelopes as NDJSON

- Classification: CLI automation
- Source anchor: `mp util dump-mailbox --json [--mailbox ...]`, `src/dump.rs`, `docs/dump-allow-list.md`, `tests/dump_mailbox_integration.rs`
- Daemon surface: `message.list` with `projection: "envelope"`, whose output must stay byte-identical to the direct read
- GUI location: not required (CLI automation)
- Validation: `tests/dump_mailbox_integration.rs`, `tests/daemon_read_slice.rs`
- Status: routed (P4-U4); GUI not started
- Note: three contracts survive the move to an RPC data source: two runs over an unchanged store are byte-identical, `--json` stays required, and no filesystem path appears in the output. P4-U4 shipped the dump as a projection of `message.list` rather than the `message.dump` this row first proposed: the records answer the same question a listing does, one answer per account covers every selected mailbox in the dump's own sort order, and the client re-serialises `dump::EnvelopeRecord` with `dump::to_ndjson`, so the ordering contract and the field order stay in the module that owns them.

### LST-13 Coalesce queued input before repainting

- Classification: GUI parity
- Source anchor: `MAX_COALESCED_EVENTS` (`clients/tui/src/lib.rs:47`), `COALESCE_BUDGET` (`clients/tui/src/lib.rs:55`) and the drain in `clients/tui/src/lib.rs`, `poll_pending_event` (`clients/tui/src/event.rs:32`), `Action::suspends_terminal` (`clients/tui/src/app/types.rs:1716`)
- Daemon surface: client-side; the obligation is that a held key does not produce one round trip per repeat
- GUI location: clients/desktop (M1, #0129)
- Validation: unit tests in `clients/tui/src/lib.rs`
- Status: not started
- Note: event order is preserved, so leader keys and resizes are unaffected; the drain stops when the app is no longer running or an action hands the terminal to `$EDITOR`, whose GUI counterpart is the handoff into the Neovim PTY.

## Reading and rendering

### RD-01 Read one received message from the local store while offline

- Classification: GUI parity
- Source anchor: `mp mail show <selector> [--mailbox]`, `src/read_cmd.rs`, `tests/cli_read_surface_integration.rs`
- Daemon surface: `message.get`, addressed by `"<mailbox>/<uid>"` or by the selector the daemon resolves
- GUI location: clients/desktop: the reader pane shows the selected message's headers above its `message.html` rendition, loaded from the `mpmsg` scheme in a sandboxed frame whose only script is the app's bridge, admitted by a per-response nonce (M1, #0129; PERSO-81)
- Validation: `tests/cli_read_surface_integration.rs`, `tests/daemon_read_slice.rs`; `clients/desktop/src/components/reader/reader.test.tsx` (`loads the mpmsg URL in a sandbox that runs scripts but never on the app's origin, with no referrer`), `clients/desktop/src/components/reader/bridge.test.ts`, `clients/desktop/src-tauri/src/commands.rs` (`a_message_reads_as_text_and_as_meta`), `clients/desktop/src-tauri/src/reader.rs` (`the_path_parses_into_an_account_and_a_row`)
- Status: routed (P4-U4); GUI shipped (M1, #0129)
- Note: the selector crosses the socket unresolved, because resolving one needs the store the client no longer has; which account it names stays a client-side decision.

### RD-02 Emit one message as a single JSON object with headers, attachments, and body

- Classification: CLI automation
- Source anchor: `mp mail show --json`, `src/main.rs`, `src/read_cmd.rs`
- Daemon surface: `message.get`, whose result *is* this record
- GUI location: not required (CLI automation)
- Validation: `tests/cli_read_surface_integration.rs`, `tests/daemon_read_slice.rs`
- Status: routed (P4-U4); GUI not started
- Note: there is no second JSON projection. `message.get` returns `read_cmd::ShownMessage` field for field and `--json` prints it re-serialised, so the machine-facing answer cannot drift from the one the text layout renders.

### RD-03 Read HTML-dominant mail as the plain text flattened out of the markup

- Classification: GUI parity
- Source anchor: `wrap_and_style_body` (`clients/tui/src/ui/preview.rs:522`) over the body `parse::html_to_plain` (`src/parse.rs:199`) produced at ingest
- Daemon surface: `message.get` returns the flattened body
- GUI location: clients/desktop: the reader frame shows the `message.html` rendition, and a message without markup as escaped text (M1, #0129)
- Validation: unit tests in `clients/tui/src/ui/preview.rs`, `src/parse.rs`, `tests/daemon_read_slice.rs`; `clients/desktop/src-tauri/src/reader.rs` (`a_message_without_markup_is_served_as_escaped_text`), `clients/desktop/src/components/reader/reader.test.tsx` (`no longer fetches a plain-text body: the frame is the only path`)
- Status: routed for `mp mail show` (P4-U4); GUI shipped (M1, #0129)
- Note: #0111 retired the html2text rich render #0091 had added, so links, emphasis, tables, and lists arrive as a wrapped block and `b` / `tb` is the styled view.
  The GUI reader shows the `message.html` rendition in a sandboxed frame instead, and falls back to this plain text for a message without markup.

### RD-04 Headers pane with Bcc, Reply-To, the attachment marker, and clamped scrolling

- Classification: GUI parity
- Source anchor: `clients/tui/src/ui/headers.rs`, the HEADERS keymap section
- Daemon surface: `message.get` header block
- GUI location: clients/desktop (M1, #0131 read slice)
- Validation: unit tests in `clients/tui/src/ui/headers.rs`, TUI golden frames
- Status: not started

### RD-05 Inline image rendering in the reader

- Classification: GUI parity
- Source anchor: none; `clients/tui/src/images.rs` was deleted with the `ratatui-image` and `image` dependencies and the startup graphics-capability probe
- Daemon surface: `message.html`, whose rendition inlines `cid:` images as `data:` URIs
- GUI location: clients/desktop (M1, #0131 read slice), inside the sandboxed `message.html` frame
- Validation: `the_browser_rendition_inlines_cid_images_as_data_uris` (`src/tui_tests/actions_store.rs`) covers the inlining; no GUI test yet
- Status: retired from the TUI by #0109; GUI not started
- Note: `parse::inline_images` (`src/parse.rs:1078`) and `parse::embed_inline_images` (`src/parse.rs:1037`) remain, feeding the browser view, the `.html` companion and the `message.html` rendition the GUI reader loads.

### RD-06 Open a message read-only in `$EDITOR` as a Markdown rendition

- Classification: GUI parity
- Source anchor: TUI `e` (`clients/tui/src/app/keymap.rs:915`), search overlay `e`; `Enter` on a list row focuses the body pane since PERSO-92, as in the desktop client, so `e` alone opens `$EDITOR`
- Daemon surface: `message.materialise_markdown` `{account, row_id|id|selector, mailbox?}`, the third member of the handle family
- GUI location: clients/desktop: `e` on a received message, in a mailbox or on a stored search hit, opens the rendition by a draft's route: with a terminal editor `message_markdown_path` materialises it and `terminal_spawn` runs the editor on it in the reader area's embedded pane, which closes when the editor exits, and with a GUI editor `message_markdown_open` opens it in the external editor; Enter focuses the reader, as in the TUI the reader shows on Enter; on a draft `e` still edits it, and on a server-only hit it opens the daemon's rendition of the server's copy, as the TUI overlay's `e` does (PERSO-92, PERSO-155; shell.md, "Compose", "A message's rendition")
- Validation: TUI golden frames, `clients/tui/src/app/keys.rs` (`e_on_a_received_row_opens_the_editor`, `e_in_the_body_pane_opens_the_editor`, `a_draft_keeps_e_for_editing_and_enter_reads_it`); `clients/desktop/src/keymap/keymap.test.tsx` (`e on a message opens its Markdown rendition in the editor and Enter focuses the reader; on a draft e edits it (PERSO-92)`, `on a server-only hit, e, to and ts read the server's copy through the hit's address, with no fetch first (PERSO-155)`), `clients/desktop/src/components/compose/embedded.test.tsx` (`e on a received message opens its read-only rendition in the reader area like a draft, and code 0 brings the message back (PERSO-92)`, `a rendition's editor that fails keeps its pane, says nothing of a save, and Reopen writes the rendition again (PERSO-92)`, `0 from a message's rendition gives the focus back to the list too (PERSO-124)`), `clients/tui/src/actions.rs` (`a_clean_return_from_e_puts_the_keyboard_back_on_the_list`), `clients/desktop/src-tauri/src/daemon_files.rs` (`message_markdown_path_on_answers_the_read_only_rendition_and_opens_nothing`, `message_markdown_open_on_journals_the_editor_on_the_daemons_rendition`, `message_markdown_open_on_a_row_the_store_lost_is_not_found_and_opens_nothing`, `message_markdown_path_on_a_server_only_hit_is_the_daemons_rendition`)
- Status: routed (P5-U10c-I1); GUI shipped (PERSO-92)
- Note: the handle keeps its blob alive until release or expiry (`ANO-6`), and the file is written 0444 so `$EDITOR` opens it read-only (#0075).
  The desktop leaves the handle to expire, as it does an opened attachment's, on either route; the TUI releases it on exit.
  The TUI's search overlay says a row the store lost and the editor's return on its own line, since it hides the status line (PERSO-216, `the_search_overlays_e_on_a_hit_says_how_it_went_on_the_overlays_line` in `src/tui_tests/actions_store.rs`).
  The embedded pane's Reopen materialises the rendition again, since the first file may have expired.
  A terminal editor opens in a new terminal window, never in the embedded pane, which is a draft's.
  The rendition is released when the editor exits, where the pre-daemon file was unlinked; a second open of the same row is a second handle in a directory of its own, so the mode the first one left cannot stop it.
  `message.materialise_html` is not it: that renders the sender's markup for a browser, where this renders the store's own Markdown view of a message.
  The store keeps no `.md` per message, so the rendition is `store::read::render_markdown` on every call, which is what makes a handle the right shape rather than a path.
  It is the one member of the family that takes `row_id`, because the TUI holds a `MessageRef` and nothing else (#0050).

### RD-07 Copy a message's `mp://` selector to the clipboard

- Classification: GUI parity
- Source anchor: TUI `y` (`clients/tui/src/app/keymap.rs:980`)
- Daemon surface: `selector` on the `message.list` row and on the `message.search` hit, then a client-side clipboard write
- GUI location: clients/desktop: `y` copies the selected message's `mp://` selector and says "Copied <selector>" (M1, #0129), and on a draft in Drafts its file path instead, listed as "Copy the draft's file path (Drafts only)" (PERSO-100), where the TUI copies the draft's selector; the copy goes through `copyText`, and the reader's Copy menu and the palette's "Copy link (mp://)" copy the same selector (M4, #0131; reader.md, "The toolbar")
- Validation: `tests/cli_selector_contract.rs` for the selector shape; `clients/desktop/src/lib/clipboard.test.ts` (`writes the text and says what it copied`), `clients/desktop/src/components/activity/activity.test.tsx` (`the Copy menu copies the sender's address, the mp:// link and the subject`), `clients/desktop/src/keymap/keymap.test.tsx` (`y on a draft copies its file path, and on a message its mp:// selector`)
- Status: routed (P5-U10c-I1); GUI shipped (M1, #0129)
- Note: the row carries it rather than a `message.selector` query answering it, because the daemon already had the string in hand when it built the row.
  The TUI's `EmailEntry` carries the daemon's string, so `y` costs neither a round trip nor a store read; a parse-skipped draft and a server-only hit carry `None`, which are the two rows with no name to copy.
  `message.get` would answer it too, at the price of a whole-message read per clipboard copy.
  The cost is one key per row: P6-U10 measured a warm listing of 5 000 rows at 94 ms with fourteen keys, and this is the fifteenth.
  It is rendered daemon-side, so `tests/cli_selector_contract.rs`'s spelling stays the only one in the tree.

### RD-08 Copy the Markdown rendition path of a search hit

- Classification: GUI parity
- Source anchor: the search overlay `y`, the action set in `clients/tui/src/app/types.rs`
- Daemon surface: `message.materialise_markdown`, then a client-side clipboard write
- GUI location: clients/desktop, not built in M1 to M4: the palette lists the search overlay's "Copy the Markdown rendition path" with the badge "later"; the desktop materialises the rendition for `e` only (`RD-06`); a hit is a list row there, so `y` copies its selector, and the rendition's path waits for a clipboard write that survives the call's await (`copyText` must run inside the key press)
- Validation: TUI golden frames
- Status: routed (P5-U10c-I1); GUI not started
- Note: the path a `y` copies now names a file inside a handle directory, which the family releases after ten minutes: nothing reads a yanked path back, so what changed is how long a pasted one resolves.

## Selection and message actions

### MSG-01 Archive a received message on the server and locally

- Classification: GUI parity
- Source anchor: `mp mail archive <selector>... [--mailbox]` (`src/main.rs`), TUI `a` (`clients/tui/src/app/keymap.rs:935`)
- Daemon surface: `message.archive`, addressed by `row_id`, by `"<mailbox>/<uid>"` or by the selector the daemon resolves; with `settle` (the default) the daemon commits the row move and drains the owed server op before it answers, and with `settle: false`, the TUI's contract (P5-U6), it queues the pair and answers, and the account's drainer drains it once mutations have been quiet for 1.5 s (#0133)
- GUI location: clients/desktop: `a` in the list or the reader, the palette's "Archive" and the reader toolbar's Archive, each asking "Archive this email?" first; the row leaves the list at once and comes back on a refusal or a rollback (M2, #0131)
- Validation: `tests/cli_selector_contract.rs`, `tests/daemon_mutation_slice.rs`, TUI golden frames; `clients/desktop/src/keymap/keymap.test.tsx` (`a asks first, and y archives the cursor row`), `clients/desktop/src/app/events.test.tsx` (`archives a row, and the drain's invalidation keeps it gone`), `clients/desktop/src-tauri/src/commands.rs` (`an_archive_moves_every_row_in_order_and_queues`)
- Status: routed (P4-U8, TUI P5-U6); GUI shipped (M2, #0131)
- Note: over an account with no credentials the backend refuses before the store is touched, which is the half the fixture reaches; the successful drain and its rollback wait on a fake IMAP backend.
  The desktop's rollback path is covered against the fixture's `rollback` simulation only, for the same reason.

### MSG-02 Delete a received message or a local draft

- Classification: GUI parity
- Source anchor: `mp mail delete <selector>... [--mailbox]`, `mp draft delete <selector>... [--force]`, `mp draft delete --sent` (`src/main.rs`), TUI `d`
- Daemon surface: `message.delete` for received mail, `draft.discard` for a draft and for the `--sent` sweep, which is a parameter of the same method rather than one of its own
- GUI location: clients/desktop: `d`, the palette's "Delete" and the reader toolbar's Delete, after "Delete this email?"; a draft row is discarded through `draft_discard`, and a batch holding messages and drafts calls both (M2, #0131)
- Validation: `tests/draft_integration.rs`, `tests/daemon_mutation_slice.rs`; `clients/desktop/src/keymap/keymap.test.tsx` (`v marks and steps, and d with Enter deletes the marked rows in list order`, `d on a draft discards it after the confirmation`), `clients/desktop/src/app/events.test.tsx` (`discards a draft, and the state.remove that follows reloads the list without it`), `clients/desktop/src-tauri/src/fixture.rs` (`a_discarded_draft_is_removed_and_an_approved_one_refused`)
- Status: routed (P4-U8, TUI P5-U6); GUI shipped (M2, #0131)
- Note: `--force` is required to delete an approved draft because that is a queued send, and `--sent` clears every sent draft of the account and takes no selector.
  A discarded draft moves into `drafts/.retired/` and, on a mirrored account, its server copy is queued for deletion (#0143, `a_retired_draft_forgets_its_row_and_queues_the_delete` in `src/draft_mirror/tests.rs`).
  The desktop never forces, so an approved draft is refused and put back, and it has no `--sent` sweep.

### MSG-03 Toggle read and unread

- Classification: GUI parity
- Source anchor: TUI `u` (`clients/tui/src/app/keymap.rs:953`)
- Daemon surface: `message.set_read` `{account, row_id, read, settle}`
- GUI location: clients/desktop: `u` in the list or the reader, the row's "Unread" toggle, the reader toolbar and the palette; over marks, marking read wins when any marked row is unread (M2, #0131)
- Validation: `src/tui_tests/actions.rs`, TUI golden frames; `clients/desktop/src/components/mutations/mutation-ui.test.tsx` (`the flag and unread toggles act on their own row`), `clients/desktop/src/app/reducer.test.ts` (`marks read in place and moves the unread count`), `clients/desktop/src-tauri/src/commands.rs` (`flag_and_read_set_the_state_they_name`)
- Status: routed (P5-U6); GUI shipped (M2, #0131)
- Note: the daemon takes the new state rather than a toggle, and the TUI sends `settle: false`, so the row change and the owed `SetRead` commit together (#0039) and the account's drainer drains them once mutations have been quiet for 1.5 s (#0133).

### MSG-04 Toggle the `\Flagged` star

- Classification: GUI parity
- Source anchor: TUI `*` (`clients/tui/src/app/keymap.rs:962`)
- Daemon surface: `message.set_flag` `{account, row_id, flagged, settle}`
- GUI location: clients/desktop: `*` in the list or the reader, the row's "Flagged" toggle, the reader toolbar and the palette (M2, #0131)
- Validation: `src/tui_tests/actions.rs`, TUI golden frames; `clients/desktop/src/keymap/keymap.test.tsx` (`* flags the cursor row and unflags a flagged one`, `over marks, * flags them all when any is unflagged, and the marks clear`), `clients/desktop/src/app/reducer.test.ts` (`flags in place, and a refusal puts the old flag back`)
- Status: routed (P5-U6); GUI shipped (M2, #0131)
- Note: on a batch, flagging wins whenever any selected message is unflagged; the decision stays client-side, because it is a property of the selection the user can see.
- Note: flagging leaves the read bit alone, which is what a shared "set flags" method would get wrong.

### MSG-05 Move a message to another mailbox through a fuzzy picker

- Classification: GUI parity
- Source anchor: `mp mail move <selector>... <mailbox> [--mailbox]` (`src/main.rs`, PERSO-235), TUI `M`, `Action::MoveToMailbox` (`clients/tui/src/app/types.rs:1571`)
- Daemon surface: `message.move` `{account, row_id, destination, settle}` (the CLI addresses by selector and settles), plus the mailbox list from `state.bootstrap`
- GUI location: clients/desktop: `M`, the reader toolbar's Move and the palette open a picker of the account's mailboxes less Drafts and the rows' own mailbox, filtered as the name is typed; from Drafts it says "Quick-move is not available in this mailbox", the TUI's words (M2, #0131)
- Validation: `tests/cli_move.rs`, `src/tui_tests/actions.rs`, TUI golden frames; `clients/desktop/src/keymap/keymap.test.tsx` (`M opens the mailbox picker, typing filters it and Enter moves`), `clients/desktop/src/components/mutations/mutation-ui.test.tsx` (`filters as the name is typed, and Escape cancels`, `says why a Drafts row cannot move`), `clients/desktop/src-tauri/src/commands.rs` (`a_move_lands_in_the_destination_by_slug_or_label`)
- Status: routed (P5-U6); GUI shipped (M2, #0131)
- Note: a destination that is the message's own mailbox is refused by the daemon; the pickers never offer it, and `mp mail move` reports it.
- Note: two copies of one Message-ID in one mailbox are named by a selector ending in the copy's UID, which the ambiguity refusal of `mp mail move`, `mp mail archive` and `mp mail delete` lists (PERSO-239, `tests/cli_move.rs`, `two_copies_in_one_mailbox_are_listed_by_uid_and_each_resolves`); the desktop and the TUI address the row by `row_id` and never meet the ambiguity.
- Note: every listing names such a copy by that selector, `mp mail list` and `mp mail search` as the TUI's and the desktop's `y` copy, since all of them print the `selector` the daemon renders into the row (PERSO-244, `tests/cli_move.rs`, `a_listing_names_each_of_two_copies_by_its_own_selector`).
- Note: `destination` is a role, slug or sidebar label, resolved by the daemon; the client no longer checks the sidebar's `server_name`, because `find_server_name_for_role` is the same mapping read on the side that owns it.
  In the desktop a moved row leaves its list at once but shows in a destination list only after the drain's `state.invalidate` re-reads it.

### MSG-06 Multi-select and batch actions

- Classification: GUI parity
- Source anchor: TUI `v` (`clients/tui/src/app/keymap.rs:1287`), `Ctrl+a` (`clients/tui/src/app/keymap.rs:1298`), the batch actions in `clients/tui/src/app/types.rs`
- Daemon surface: one call per selected message, in the selection's order, over `message.set_read`, `message.set_flag`, `message.archive`, `message.delete`, `draft.discard`, `draft.approve` and `draft.demote`; selection stays client-side
- GUI location: clients/desktop: `v` marks the cursor row and steps, `Ctrl+a` marks every shown row, Shift+click marks a range and Cmd+click or the row's mark box one row, Escape clears the marks, and a hidden "N marked" status counts them; keys and the palette act on the marks in list order (M2, #0131)
- Validation: `src/tui_tests/actions.rs`, TUI golden frames; `clients/desktop/src/components/mutations/mutation-ui.test.tsx` (`marks rows by the box, Shift+click and Cmd+click, counts them and clears them`), `clients/desktop/src/keymap/keymap.test.tsx` (`Ctrl+a marks every row, and Escape clears the marks before the selection`), `clients/desktop/src/app/reducer.test.ts` (the multi-select cases), `clients/desktop/src-tauri/src/commands.rs` (`an_unknown_row_fails_alone_and_the_rest_go_ahead`, `a_batch_stops_at_an_error_about_the_whole_batch`)
- Status: routed (P5-U6); GUI shipped (M2, #0131)
- Note: the plain form rather than the plural address this row sketched: a reference to a row that is gone is skipped with a log line while the rest of the selection proceeds, which one call per row gives for free and a plural address would have to re-invent as a partial-failure shape. A plural address is worth taking the day a selection's round trips show up in a measurement.
  The desktop keeps that shape: one Tauri command per account carries the row ids, the Rust layer sends one daemon call per row in order with `settle: false`, a `-32602` refusal fails its row alone, and an error about the whole batch stops it.
  List windowing is off, so marking every row of a large mailbox mounts every row.

### MSG-07 Confirmation dialogs guarding destructive actions

- Classification: GUI parity
- Source anchor: the confirm variants in `clients/tui/src/app/types.rs`, covering approve, demote, archive, delete, send, send-approved, and signature deletion
- Daemon surface: client-side, over the same methods
- GUI location: clients/desktop: archive and delete ask first in a dialog ("Archive this email?" with the sender and subject, "Delete 3 emails?" over marks), `y` or Enter confirms and `n` or Escape cancels (M2, #0131); the same dialog asks "Approve 2 drafts?" and "Mark 2 drafts as draft?" over marks, "Draft is not approved. Approve and send?" or "Send this email?" before `x`, "Send all approved emails?" before `cX`, and before an outbox retry or discard, with a warning line (M3, #0131; shell.md, "Approve and demote", "Send" and "Retry and discard"); the Signatures dialog's `d` raises it over the dialog as "Delete signature '<name>'?" with the file's path (M4, #0131; shell.md, "Signatures")
- Validation: TUI golden frames; `clients/desktop/src/keymap/keymap.test.tsx` (`a asks first, and y archives the cursor row`, `n cancels the confirmation and nothing is called`, `cA over marked drafts asks first, with the TUI's words, and approves the batch`, `x on a draft asks the TUI's approve-and-send question, and y sends it with the hold`, `x on received mail says it needs a draft, and n cancels a send`), `clients/desktop/src/components/mutations/mutation-ui.test.tsx` (`Archive asks first and archives on confirm`, `Delete asks first, and Cancel deletes nothing`), `clients/desktop/src/components/outbox/outbox.test.tsx` (`R retries the cursor row after the warning, and the settle says how it ended`), `clients/desktop/src/components/signatures/signatures.test.tsx` (`d asks first with the file's path; n keeps it, y deletes it`)
- Status: GUI shipped (M2, #0131) for archive and delete, (M3, #0131) for approve, demote, send and send-approved, and (M4, #0131) for signature deletion
- Note: archive asks for confirmation in the desktop as the TUI does, since the daemon has no undo for it.

### MSG-08 Mark a message read on an explicit open

- Classification: GUI parity
- Source anchor: `mark_open_read` (`clients/tui/src/commands.rs:1445`), reached from the received-row branch of `Action::EditCurrent` and from `Action::MarkAsRead`, which `queue_mark_open_read` (defined at `clients/tui/src/app/mod.rs:1230`, pushed from `clients/tui/src/app/keys.rs:322`, `:336` and `:560`) queues on a focus move into the body pane, `Tab`, `Shift+Tab` or `Enter` (PERSO-92)
- Daemon surface: `message.set_read` carrying the opened `MessageRef` as `row_id`
- GUI location: clients/desktop: Enter on a row, a double-click on a row or a search hit, and Tab or Shift+Tab landing in the reader each mark an unread message read once; a cursor move or a single click marks nothing (M2, #0131)
- Validation: `clients/tui/src/commands.rs` unit tests, `src/tui_tests/actions.rs`; `clients/desktop/src/components/mutations/mutation-ui.test.tsx` (`moving the cursor marks nothing; Enter on an unread row marks it read once`, `Tab into the reader and a double-click open an unread row and mark it read`)
- Status: routed (P5-U6); GUI shipped (M2, #0131)
- Note: #0110 retired the #0087 trigger that fired on every cursor move, so walking the list marks nothing and the GUI marks on the open rather than on selection; the action carries the `MessageRef` the open resolved, so a coalesced key batch marks the row that was opened.

### MSG-09 Optimistic local mutation state reconciled against the server

- Classification: GUI parity
- Source anchor: `src/pending_ops.rs`, `src/ops.rs`
- Daemon surface: `state.event` carrying pending and reconciled states
- GUI location: clients/desktop: every change applies at once and keeps one saved state per axis of the row (`clients/desktop/src/app/pending.ts`), a row in flight is `aria-busy` with a pending mark, and a refusal, a thrown command or a `mutations.rolled_back` puts the saved state back with a notice in the activity area (M2, #0131)
- Validation: unit tests in `src/pending_ops.rs`, `src/ops.rs`; `clients/desktop/src/app/reducer.test.ts` (the "mutations and pending state" block), `clients/desktop/src/app/mutations.test.ts`, `clients/desktop/src/app/events.test.tsx` (`drops a list read that started before the archive and landed after it`, `brings rows back on a rollback and says so`)
- Status: GUI shipped (M2, #0131) as a client-side model; the daemon publishes no per-row pending state
- Note: a mutation publishes no event of its own, and `mutations.rolled_back` names a count per account and no row, so the desktop puts back every row of that account still pending and re-reads its lists.
  A list generation per list, the TUI's `mailbox_load_generation`, drops a list read that started before a change, and every list answer is laid under the pending changes.
  The daemon has no undo for archive, delete or move, so the rollback notice is the only undo surface.
  Search hits streamed from the server are not laid under the pending changes.

### MSG-10 Block a sender, moving its mail to Junk now and as it arrives

- Classification: GUI parity
- Source anchor: `mp block add <address|@domain> [--keep-existing]`, `mp block remove`, `mp block list` (`src/main.rs`, PERSO-261); the TUI's `B` chooser, from the list, the reader and a server-search hit in the local store, and `sb` list (`clients/tui/src/app/keymap.rs`, `clients/tui/src/app/keys.rs`, `BlockChooser` and `BlockedSendersOverlay` in `clients/tui/src/app/types.rs`); the list, the scan and the moves in `src/daemon/senders.rs`, the post-tick runner in `src/daemon/runtime/sender_runner.rs`; the address a client offers to block is `mp_core::parse::comparable_address` of the address a reply goes to, and what the list takes, the user's own addresses and their domains refused, is `mp_core::blocklist`
- Daemon surface: `sender.block` `{address, move_existing?}`, `sender.unblock` `{address}`, `sender.list`, and the lifecycle event `sender.blocklist_changed` `{entries}`; the moves are `message.move`'s queued path, so the counts change as a move's do; `sender.block` refuses one of the user's own addresses or its domain with `-32602`
- GUI location: clients/desktop: `B` from the list or the reader, the reader toolbar's "Block sender" and the palette's "Block the sender (address or @domain), its mail to Junk" open the Block sender chooser on the cursor message's sender, its address or its `@domain`, which names what Enter blocks and says the Inbox mail moves to Junk, and does not offer the user's own address or domain, nor an address whose local part needs its quotes, saying why on the row, or opens nothing when it would offer neither; the notice counts what moved per account and gives the daemon's sentence for each account with no Junk folder; `sb` from every view and the palette's "Blocked senders (unblock one)" open the Blocked senders dialog, whose `u` unblocks the cursor entry, kept live by `sender.blocklist_changed` (PERSO-261; shell.md, "Blocked senders", rust-layer.md, "Blocked senders")
- Validation: `tests/daemon_block_senders.rs` (`blocking_an_own_address_or_its_domain_is_refused`, and `mp block add @example.com` refused in `mp_block_unblock_and_blocked_round_trip`), unit tests in `src/daemon/senders.rs` and `crates/mp-core/src/blocklist.rs`, the `sender.*` fixtures in `crates/mp-protocol/fixtures/`, `crates/mp-core/src/parse.rs` (`an_address_is_compared_lowercase_and_unquoted_where_it_can_be`); the TUI's `clients/tui/src/block_tests.rs` (`the_chooser_offers_the_reply_address_and_its_domain`, `b_opens_the_chooser_on_the_sender_and_calls_nothing_until_enter`, `enter_blocks_the_picked_entry_and_the_status_line_counts_the_moves`, `a_refused_block_is_the_daemons_sentence`, `b_on_a_draft_or_an_addressless_sender_says_why`, `the_chooser_does_not_offer_the_users_own_address_or_domain`, `a_quoted_address_the_list_cannot_hold_offers_only_its_domain`, `b_in_the_search_results_blocks_a_hit_in_the_store`, `b_offers_no_entry_that_blocks_the_users_own_mail`, `a_block_that_moved_the_open_inbox_leaves_it_to_the_daemons_events`, `a_block_that_moved_another_account_drops_its_caches`, `sb_lists_the_blocked_senders_and_u_unblocks_the_cursor_entry`, `a_blocklist_changed_event_replaces_the_open_list`, `the_palette_offers_both_and_runs_them`), `src/tui_tests/senders.rs` (`b_blocks_through_the_daemon_and_sb_unblocks`, over the real methods), golden frames `golden_block_chooser`, `golden_block_chooser_own_domain` and `golden_blocked_senders`, the first and last with their daemon twins; `clients/desktop/src/components/senders/senders.test.tsx` (`B opens the chooser on the sender's address and its domain; Escape blocks nothing`, `d picks the domain and Enter blocks it: the Inbox mail moves to Junk and the notice counts it and names the account with no Junk folder`, `the user's own domain is not offered: its row says why, d and j stay on the address, and Enter blocks the address`, `an address whose local part needs its quotes is not offered: the chooser opens on its domain, and a and k stay there`, `B on the user's own message opens nothing and says why`, `an own domain the configuration gained after the chooser opened is the daemon's refusal, in the chooser`, `the Block button blocks the address, and a sender already blocked says so`, `a refused block keeps the chooser open with the daemon's sentence`, `the palette's row and the reader's button open the chooser; with no message the palette says so`, `both rows are in the palette under the TUI's keys`, `sb lists the blocked senders; u unblocks the cursor entry and the list follows`, `stays live: another client's block or unblock replaces the open list, the cursor kept on its entry`, `the palette's row opens it from another view, and q closes it`), `clients/desktop/src/app/senders.test.ts`, `clients/desktop/src-tauri/src/senders.rs` (`a_block_adds_the_entry_lowercase_and_names_each_account_with_no_junk_folder`, `an_unblock_removes_the_entry_and_one_not_listed_changes_nothing`, `an_entry_that_is_no_sender_is_refused_with_the_daemons_sentence`, `an_own_address_or_its_domain_is_refused_with_the_daemons_sentence`)
- Status: CLI routed (PERSO-261); routed in the TUI (PERSO-261); GUI shipped (PERSO-261)
- Note: one list for every account, kept by the daemon in `<data_dir>/blocked-senders.json`; no rule is written on the server, so blocked mail moves only while the daemon runs (decision log, 2026-11-06).
  The TUI and the desktop always move the mail already in each Inbox; `mp block add --keep-existing`, which leaves it, and blocking an address typed rather than read off a message are the CLI's alone.

### MSG-11 Leave a note on a message or a draft, or for a new email, and see its state on the row

- Classification: GUI parity
- Source anchor: `mp notes add <selector>... --text`, `mp notes new --text`, `mp notes edit <id> --text`, `mp notes done`, `mp notes clear [--done]` (`src/main.rs`, PERSO-315, PERSO-443); the file, its edits and the row marks in `src/daemon/notes.rs`, the family in `src/daemon/methods/note.rs`
- Daemon surface: `note.set` `{account?, selector?, id?, text}`, `note.set_many` `{account?, selectors, text}`, `note.get` `{account?, selector}`, `note.done` `{account?, selector?, id?, result}`, `note.clear` `{account?, selector?, id?}`, `note.clear_done`, and the lifecycle event `note.changed` `{notes}`; `message.list`, the streamed listings, `message.search` and `draft.list` rows and `message.thread` members carry `note`, the state of the note on the mail, and a conversation row the most pressing among its members'
- TUI location: `n` in the list, the reading panes and the Drafts list opens a one-line text prompt over the list with its keys in a box below it (Enter saves through `note.set`, or `note.set_many` on a `v` selection, Ctrl+S saves and sends, Esc cancels); a noted row opens on its text, a done one on an empty line under its result, and an empty Enter clears the note of a noted mail; the glyph after the star shows open, handed off or done; `fN` keeps the noted mail; the reading pane shows the note and a done note's result in a band above the body (`note.get`); `note.changed` patches the rows (`clients/tui/src/app/notes.rs`)
- GUI location: clients/desktop: `n` from the list, the reader and the Drafts list, and the palette's "Note for the agent (a line of free text)", open the note prompt, one text field, on the marked rows or the cursor row (Enter saves, ⌘S or Ctrl+S saves and sends); a noted mail opens on its text, a done one on an empty field under its result, and an empty save or the Clear button clears the note of a noted mail; a glyph beside the star shows open, handed off or done, `fN` and the list header's button keep the noted mail, and the reader shows the note, and its result once done, in a band above the body, all kept live by `note.changed` (PERSO-315; shell.md, "Notes on mail", rust-layer.md, "Notes on mail")
- Validation: `tests/daemon_notes.rs` (`a_note_on_a_message_marks_its_row_and_every_client_hears_it`, `the_streamed_rows_carry_the_note`, `a_note_is_replaced_closed_and_cleared`, `the_refusals_say_why`, `several_notes_a_draft_and_a_new_email`, `the_notes_survive_a_store_rebuild`, `a_note_follows_its_message_into_the_archive`, `a_note_whose_message_is_gone_everywhere_is_orphaned`, `dropping_the_account_orphans_its_notes`, `a_sent_drafts_note_follows_the_message_it_went_out_as`, `a_conversation_and_its_members_carry_their_notes`, `an_old_notes_file_with_presets_still_loads`, `a_config_with_retired_presets_still_runs`, `config_validate_refuses_an_agent_harness_without_a_command`, `mp_notes_round_trip`), unit tests in `src/daemon/notes.rs` and `src/daemon/methods/note.rs`, `crates/mp-core/src/config.rs` (`a_retired_notes_presets_table_loads_with_a_warning`), the `note.*` fixtures in `crates/mp-protocol/fixtures/`; the TUI's `clients/tui/src/notes_tests.rs` (`n_opens_on_the_text_line_and_enter_sets_the_note`, `enter_on_an_empty_line_clears_a_note_and_is_refused_without_one`, `backspace_on_an_empty_line_does_nothing`, `n_on_a_selection_sets_the_note_on_each_row`, `n_on_a_selection_of_one_noted_row_edits_and_clears_its_note`, `n_on_a_noted_row_edits_it_and_on_a_done_one_takes_a_new_instruction`, `note_changed_patches_the_rows_and_fn_lists_the_noted`), the prompt's unit tests in `clients/tui/src/app/notes.rs`, `clients/tui/src/ui/list.rs` (`the_note_glyph_names_its_state_after_the_star`), golden frames `golden_mail_view_with_notes`, `golden_mail_view_note_prompt` and `golden_mail_view_note_prompt_done`; `clients/desktop/src/components/notes/notes.test.tsx` (`n opens on the text line; Enter saves the free text and the row shows its glyph`, `an empty Enter on unnoted mail is refused with a sentence, a letter is text, and Escape writes nothing`, `on marked rows the note goes on each through note_set_many`, `n on a noted mail opens on its text, Backspace on an empty line keeps the note, and an empty Enter clears it`, `n on a done note shows its result above an empty line: typing gives it a new instruction, Clear removes it`, `fN shows only the noted rows, and again every row`, `the reader shows the note's band, and its result once the agent closed it`), `clients/desktop/src/app/notes.test.ts`, `clients/desktop/src/fixture/notes.test.ts`, `clients/desktop/src-tauri/src/notes.rs` (`a_note_set_on_a_message_marks_its_row_and_publishes_the_list`) and `src-tauri/src/fixture/notes.rs`
- Status: shipped in the CLI, the TUI and the desktop (PERSO-315)
- Note: one file for every account, kept by the daemon in `<data_dir>/notes.json`, so a note survives a rebuilt store (decision log, 2026-11-16).
  A note is on the message's account and `Message-ID`, not on a mailbox, so it follows an archived or moved message and every copy carries it, and a sent draft's note moves onto the message it went out as.
  A note whose mail is gone, a draft deleted or a message no mailbox holds any more, stays, marked orphaned, until it is cleared.

### MSG-12 Hand the open notes to a coding agent as one prompt

- Classification: GUI parity
- Source anchor: `mp notes list [--state]`, `mp notes export [--handoff] [--id]...` (`src/main.rs`, PERSO-315), `mp notes send [--json]` (`src/main.rs`, `routed_notes_send`, PERSO-428): `note.export`, the batch file under `<data_dir>/notes/` (`mp_core::agent_batch::write_batch`), `mp_core::agent_send::send` to the pi in the hc terminal `email`, a new one started in the background when none runs, then `note.handoff` on the ids it exported; the batch prompt in `src/daemon/notes.rs` (`render`); the agent and where it opens are `[agent]` (`mp_core::config::AgentConfig`), which the clients read
- Daemon surface: `note.list` `{state?}`, `note.export` `{ids?}` and `note.handoff` `{ids?}`, both answering `{text, ids}`, and `note.changed`
- TUI location: `N` opens the notes list across accounts: Enter opens the mail, `a` adds a note for a new email, `e` edits, `d` drops, `D` clears the done ones, `y` copies the export, `x` sends the open notes to the agent: `note.export`, the batch file under `<data_dir>/notes/`, then, inside the Herdr app or the Herdr TUI with pi as the harness, `mp_core::agent_send::send` to the pi in the hc terminal `email` (sent, queued after its turn, steered, or a new one started in a pane split right of the TUI, or a new tab of the Herdr app's space on a machine it shows over ssh; `clients/tui/src/agent_launch.rs::send_to_agent`), else a new agent opened by `[agent] open_in` (tmux or WezTerm split right, this terminal, Paseo, or the clipboard, which only copies the prompt and marks nothing; `clients/tui/src/agent_launch.rs`), then `note.handoff` on the ids it exported once the agent has them; in the note prompt `Ctrl+S` saves the note, then sends (PERSO-428)
- GUI location: clients/desktop: `N` in Mail and the palette's "Notes for the agent (every account)" open the notes list across accounts, live on `note.changed`, where Enter opens the note's mail, `a` adds a note for a new email, `e` edits, `d` drops, `D` clears the done notes, `y` copies the export and `x` sends the open notes to the agent: by `open_in`, `clipboard` copies only, `paseo` runs a detached `paseo run`, `desktop-panel` opens a terminal panel to the right of the reader, which stays until closed and can be hidden, and anything else sends them as the TUI does to the pi in the hc terminal `email`, started in a new Herdr app tab or detached when none runs, the panel when the harness is not pi or `hc` is missing; the note prompt's ⌘S or Ctrl+S saves, then sends; only the exported notes are marked handed off, once the agent has them (PERSO-315, PERSO-428; shell.md, "Notes on mail", rust-layer.md, "The agent")
- Validation: `tests/daemon_notes.rs` (`the_export_changes_nothing_and_the_hand_off_marks_its_notes`, `mp_notes_round_trip`, `mp_notes_send_gives_the_open_notes_to_the_agent`), `src/main.rs` (`mp_notes_send_sends_to_a_free_agent_and_queues_for_a_busy_one`, `mp_notes_send_starts_an_agent_in_the_background`, `mp_notes_send_refuses_without_hc_or_with_a_blocked_agent`, `mp_notes_send_takes_only_pi`), `src/daemon/notes.rs` (`the_batch_prompt`, an insta snapshot, `the_export_fixture_is_the_rendered_prompt`, `a_hand_off_marks_the_open_notes_it_gives`), `crates/mp-core/src/config.rs` (`the_agent_defaults_to_pi_and_its_commands_add_to_the_built_in_ones`); the TUI's `clients/tui/src/notes_tests.rs` (`the_notes_list_drops_copies_and_hands_off`, `x_marks_the_exported_notes_handed_off_only_once_the_agent_started`, `x_in_the_herdr_app_sends_to_the_running_agent`, `x_to_an_agent_that_cannot_take_the_notes_marks_nothing`, `x_in_a_herdr_pane_routes_and_an_unroutable_agent_starts_anew`, `send_now_saves_the_note_then_sends_the_open_notes`, `the_notes_list_adds_a_new_email_note_and_edits_one`, `enter_on_a_note_opens_its_mail`), `clients/tui/src/agent_launch.rs` (`auto_takes_the_first_multiplexer_the_tui_runs_in`, `the_herdr_app_without_a_space_falls_back_to_the_next_option`, `the_herdr_app_splits_a_pane_or_opens_a_tab_of_the_space`, `each_place_builds_its_own_command_line`, `the_command_takes_the_batch_file_and_the_date`), golden frame `golden_notes_overlay`; `clients/desktop/src/components/notes/notes.test.tsx` (`N lists every note newest first; d drops the cursor note, D clears the done ones, and a adds a note for a new email`, `e edits the cursor note, Enter opens its mail, and y copies the batch prompt`, `x sends the open notes to the agent through hc, marks them once it has them, and names what happened`, `a send hc cannot route (no hc, or not pi) opens the agent in the panel, as before`, `open_in = desktop-panel opens the agent in the panel beside the reader, and marks the notes handed off once it started`, `an agent that does not start leaves the notes open and says why`, `open_in = clipboard copies the prompt and marks nothing; open_in = paseo runs paseo and marks the notes`), `clients/desktop/src-tauri/src/agent.rs` (`the_desktop_sends_through_hc_but_to_its_panel_clipboard_and_paseo`, `every_send_outcome_names_itself`, `batch_and_date_are_replaced_in_every_word`, `writing_a_batch_prunes_the_batches_older_than_a_week`), `crates/mp-core/src/agent_batch.rs` (`pruning_deletes_only_the_batch_files_older_than_a_week`, `the_batch_file_is_written_under_its_moment`, `writing_a_batch_prunes_the_batches_older_than_a_week`), `src-tauri/src/notes.rs` (`a_handoff_marks_the_exported_notes_and_a_refusal_is_the_daemons_sentence`)
- Status: shipped in the CLI, the TUI and the desktop (PERSO-315, PERSO-428)
- Note: the daemon alone renders the prompt, so every client hands an agent the same text; the CLI prints it for a shell to pipe where it wants (`mp notes export --handoff > notes.md`), and `mp notes send` gives it to the pi in the hc terminal `email` as the TUI's `x` does, refusing with the notes left open when `hc` is missing, `[agent] harness` is not pi or the agent waits for an answer.

## Drafts, composition, reply, and forward

### DFT-01 Create a draft from the template and print its selector

- Classification: GUI parity
- Source anchor: `mp draft new <name>` (`src/main.rs`), TUI `cn` (`clients/tui/src/app/keymap.rs:733`)
- Daemon surface: `draft.create`
- GUI location: clients/desktop: `cn` from any pane or the palette's "New draft" opens the wizard, whose submit calls `draft_create` with the recipients, the signature and any inline body, and opens the file in the editor unless a body was typed (M3, #0131; shell.md, "Compose", "The wizard")
- Validation: `tests/draft_integration.rs`, `tests/daemon_draft_slice.rs`; `clients/desktop/src/keymap/keymap.test.tsx` (`cn opens the new-draft wizard for the shown account`), `clients/desktop/src/components/compose/compose.test.tsx` (`Enter moves to the next field, and Cmd+Enter creates the draft and opens it in the editor`, `shows the daemon's refusal in the dialog, which stays open`), `clients/desktop/src-tauri/src/commands.rs` (`a_created_draft_is_a_file_with_frontmatter_and_a_taken_name_is_refused`); the focus after the editor: `clients/tui/src/actions.rs` (`a_clean_return_from_a_new_drafts_editor_puts_the_keyboard_back_on_the_list`)
- Status: routed (P4-U6); GUI shipped (M3, #0131)
- Note: the desktop prints no selector; the new draft's file opens in the editor and its row appears in Drafts through `draft.changed`.
- Note: as after `e` (DFT-07), an editor that returns cleanly gives the keyboard back to the list in both clients, the TUI's `cn` from the headers or body pane it was pressed in and onto the list it was pressed over, since it does not switch to Drafts; a failed editor keeps the focus, and a body typed in the wizard opens no editor and moves nothing (PERSO-129).

### DFT-02 List the account's drafts, optionally filtered by status

- Classification: GUI parity
- Source anchor: `mp draft list [--status]`, `src/main.rs`
- Daemon surface: `draft.list`
- TUI location: the Drafts mailbox lists every draft, an approved one with the approved glyph after its server state and one being sent with the sending glyph before it, from this window's `x` or `cX` until the send settles and while any window's undo hold names it (PERSO-442, `clients/tui/src/ui/list.rs`)
- GUI location: clients/desktop: the Drafts mailbox lists every draft with its status pill (`draft`, `approved`), a pencil badge while the editor has it, a "sending" badge while a send runs, and a file that does not parse as an `invalid` row named by its stem (M3, #0131; shell.md, "Draft rows")
- Validation: `tests/draft_integration.rs`, `tests/daemon_draft_slice.rs`; `clients/desktop/src/app/events.test.tsx` (`a draft.invalid from the editor turns the row invalid and keeps it selected`), `clients/desktop/src/components/compose/compose.test.tsx` (`ends when the draft is removed, and shows the editing mark on its row until then`), `clients/desktop/src-tauri/src/fixture.rs` (`the_seeded_drafts_are_files_with_frontmatter_in_a_per_run_dir`); `clients/tui/src/sending_tests.rs`, `clients/tui/src/ui/list.rs` (`an_approved_draft_shows_the_approved_glyph_last`)
- Status: routed (P4-U6); GUI shipped (M3, #0131) for the listing with each draft's status; there is no status filter

### DFT-03 Validate draft frontmatter

- Classification: GUI parity
- Source anchor: `mp draft validate [selector]`, `src/draft.rs`
- Daemon surface: `draft.validate`
- GUI location: clients/desktop: the draft preview in the reader shows `draft_validate`'s report, "Valid" or "Not sendable" with the error and the warnings, and `send_draft` validates before it approves, so a draft that does not validate keeps its status (M3, #0131; reader.md, "Drafts and server-only hits", and shell.md, "Send")
- Validation: `tests/draft_integration.rs`, `tests/daemon_draft_slice.rs`, unit tests in `src/draft.rs`; `clients/desktop/src/components/compose/compose.test.tsx` (`shows the headers, the status, the validation and the body of the selected draft`), `clients/desktop/src-tauri/src/commands.rs` (`validate_preview_and_signatures_answer_from_the_files`, `a_draft_that_does_not_validate_keeps_its_status_and_is_not_sent`)
- Status: routed (P4-U6); GUI shipped (M3, #0131)
- Note: an invalid draft stays editable and cannot be approved or sent.

### DFT-04 Approve a draft and demote it back to draft status

- Classification: GUI parity
- Source anchor: `mp draft approve`, `mp draft unapprove` (`src/main.rs`), TUI `cA` and `cD` (`clients/tui/src/app/keymap.rs:1360-1370`)
- Daemon surface: `draft.approve`, `draft.demote`, resolved through `draft.path` first so the client knows the previous status
- GUI location: clients/desktop: `cA` and `cD` in Drafts, the palette and the draft preview's Approve and Back to draft buttons, on the marked drafts after a confirmation or on the cursor draft at once; the status changes in the list as a pending axis, and a draft that does not parse is refused alone with the diagnostic and the path (M3, #0131; shell.md, "Approve and demote")
- Validation: `tests/draft_integration.rs`, `tests/daemon_draft_slice.rs`; `clients/desktop/src/keymap/keymap.test.tsx` (`cA approves the cursor draft and cD puts it back`, `cA over marked drafts asks first, with the TUI's words, and approves the batch`), `clients/desktop/src/components/compose/compose.test.tsx` (`a draft that does not parse is refused, and the alert names why and where`), `clients/desktop/src-tauri/src/commands.rs` (`approve_refuses_an_invalid_draft_with_its_payload_and_goes_on`)
- Status: routed (P4-U6); GUI shipped (M3, #0131)

### DFT-05 Preview a draft as a dry run through a bare selector

- Classification: GUI parity
- Source anchor: the top-level positional `[SELECTOR]` argument in `src/main.rs`
- Daemon surface: `draft.preview`
- GUI location: clients/desktop: Enter on a draft shows `DraftPreview` in the reader, with From, To, Cc, Bcc, the status, the whole body (`draft.preview` with `full: true`, where the dry run cuts it at 500 characters) and the file path (M3, #0131; PERSO-101; reader.md, "Drafts and server-only hits")
- Validation: `tests/cli_selector_contract.rs`, `tests/mime_oracle_integration.rs`, `tests/daemon_draft_slice.rs` (`draft_preview_full_carries_the_whole_body`); `clients/desktop/src-tauri/src/commands.rs` (`the_draft_preview_carries_the_whole_body`); `clients/desktop/src/components/compose/compose.test.tsx` (`Enter opens a draft's preview in the reader`, `shows the headers, the status, the validation and the body of the selected draft`)
- Status: routed (P4-U6); GUI shipped (M3, #0131)
- Note: the send confirmation shows the TUI's "To: <to> - <subject>" line rather than the dry run.

### DFT-06 Resolve a draft selector to its filesystem path

- Classification: CLI automation
- Source anchor: `mp draft path <selector>`, `src/main.rs`, `src/selector.rs`
- Daemon surface: `draft.path`
- GUI location: not required (CLI automation)
- Validation: `tests/cli_selector_contract.rs`, `tests/daemon_draft_slice.rs`
- Status: routed (P5-U6); the desktop resolves `e`, `ce` and the draft attachment commands through it (M3, #0131)
- Note: the only selector-to-path edge, and the handle external editors and agents use, so it stays supported under the filesystem boundary.
  It is also every draft-only key of the TUI since P5-U6: `cursor_draft` resolves the file under the cursor through it, where it used to open the store's drafts index.
  The lookup had two outcomes (not in the index, and the index could not be read) where `draft.path` has one refusal, so the second status line is gone and its reason is in the log.
  Since P5-U10b (#0126) it is also the Drafts preview: `App::draft_body` asks for the path and parses the file with `mp_core::draft::parse_email_draft`, where `load_draft_body` opened the store to look the id up. The body does not travel, because both ends read the file with the same parser; what the client cannot do is turn an `id:` into a path.

### DFT-07 Edit a draft in the editor

- Classification: GUI parity
- Source anchor: `mp draft edit <selector>`, `src/main.rs`
- Daemon surface: `draft.path`, then a client-side editor session on the canonical file
- GUI location: clients/desktop: `e` on a draft, the palette and the draft preview's Edit in editor run `draft_path`, then `editor_open`, which starts the resolved external editor without waiting for it; the editing banner names the draft and the editor, with Reopen in editor and Done (M3, #0131; shell.md, "The editing banner", rust-layer.md, "Drafts and the editor")
- Validation: `tests/daemon_draft_slice.rs`, with a stub editor that records the path it was handed; `clients/desktop/src/keymap/keymap.test.tsx` (`e on a draft resolves its path and opens the editor; on a message it opens the reader`), `clients/desktop/src/components/compose/compose.test.tsx` (`names the draft and the editor; Reopen runs the editor again and Done ends the session`, `an editor that did not start is a failure notice naming what to set`), `clients/desktop/src-tauri/src/editor.rs` (`the_env_and_the_setting_win_over_visual_editor_and_the_probes`, `a_terminal_editor_in_the_environment_falls_through_to_the_probes`); the focus after the editor: `clients/desktop/src/components/compose/embedded.test.tsx` (`0 from a draft edited in the Drafts list gives the focus back to the list, on the draft's row (PERSO-124)`, `a nonzero code keeps the focus on the reader, where the pane and its output stay (PERSO-124)`), `clients/tui/src/actions.rs` (`a_clean_return_from_e_puts_the_keyboard_back_on_the_list`)
- Status: routed (P4-U6); GUI shipped (M3, #0131) through the external editor, and (M5, #0130) through the embedded session for a terminal editor
- Note: a terminal editor (`nvim`, `vim`, `hx`, ...) named by `MP_DESKTOP_EDITOR`, the `editor` setting, `$VISUAL` or `$EDITOR` opens the draft in the embedded terminal pane on the same file (shell.md, "The embedded editor"; rust-layer.md, "Terminal sessions"); a GUI editor, a probed `code`, `zed`, `subl` or `cursor`, or `open -t` keeps the external route, in that order.
- Note: an editor that returns cleanly (code 0, `:wq`) gives the keyboard back to the list in both clients, the desktop from the reader that showed the embedded editor and the TUI from the headers or body pane `e` was pressed in (PERSO-124).

### DFT-08 Create a reply or a reply-all draft from a received message

- Classification: GUI parity
- Source anchor: `mp draft reply <selector> [--all] [--mailbox]` (`src/main.rs`), TUI `r`, `cr` (`clients/tui/src/app/keymap.rs:1030`), `ca`, search overlay `r` and `R`
- Daemon surface: `draft.reply`, and `draft.create_from_message` for a hit with no local row
- GUI location: clients/desktop: `r` or `cr` and `ca` from the list or the reader, the reader toolbar's Reply and Reply all, and the palette, which open the new draft in the external editor; on a server-only hit they go through `draft_from_message` (M3, #0131; shell.md, "Compose")
- Validation: `tests/draft_integration.rs`, `tests/daemon_draft_slice.rs`, `tests/daemon_draft_from_message_slice.rs`; `clients/desktop/src/keymap/keymap.test.tsx` (`r and cr reply to the cursor row and open the draft in the editor, ca replies to all`, `on a server-only hit, r and ca build the draft from the hit's own headers, and cf and cF ask for the recipients first (PERSO-155)`), `clients/desktop/src/components/compose/compose.test.tsx` (`Reply, Reply all and Forward act on the open message`), `clients/desktop/src-tauri/src/commands.rs` (`a_reply_carries_in_reply_to_and_the_subject`); the focus after the editor: `clients/tui/src/actions.rs` (`a_clean_return_from_a_new_drafts_editor_puts_the_keyboard_back_on_the_list`)
- Status: routed (P5-U6, and P5-U10d-I for the hit with no row); GUI shipped (M3, #0131)
- Note: the TUI's four reply keys went through it in P5-U6, addressed by the `row_id` the method gained for them.
  A search hit that resolved to no local row is the one reply neither `draft.reply` nor `draft.forward` can build, because every form of their `source` is an address into the store; P5-U10d-I routed it through `draft.create_from_message` `{account, kind, message}`, where the message travels instead of an address, nothing is ingested, no unread count moves, and a hit with no `Message-ID` or in a mailbox the sidebar does not list still quotes.
- Note: as after `e` (DFT-07), an editor that returns cleanly gives the keyboard back to the list in both clients, the TUI's `r`, `cr` and `ca` from the headers or body pane they were pressed in; a failed editor keeps the focus, and the search overlay's `r` and `R` leave the focus under the overlay alone, as its `e` does (PERSO-129).

### DFT-09 Forward a message to new recipients

- Classification: GUI parity
- Source anchor: `mp draft forward <selector> [--mailbox] [--as-attachment]` (`src/main.rs`), TUI `cf` and `cF`, search overlay `w` and `cF`
- Daemon surface: `draft.forward`, with `as_attachment` for a forward as attachment, and `draft.create_from_message` for a hit with no local row
- GUI location: clients/desktop: `cf` from the list or the reader, the reader toolbar's Forward and the palette open the forward wizard with To, Cc, Bcc and a `FW: ` subject, whose submit calls `draft_forward` with `headers` and opens the draft in the external editor; a server-only hit opens the same wizard, whose submit is `draft_forward` with the hit as its source, as the TUI overlay's `w` and `cF` open it over any hit and return to the overlay (M3, #0131, PERSO-155; shell.md, "The wizard")
- Validation: `tests/draft_integration.rs`, `tests/mime_oracle_integration.rs`, `tests/daemon_draft_slice.rs`, `tests/daemon_draft_from_message_slice.rs`; `clients/desktop/src/keymap/keymap.test.tsx` (`cf on a stored message asks for the recipients first, with the forward's subject`), `clients/desktop/src-tauri/src/commands.rs` (`a_forward_carries_the_attachments_and_a_hit_is_built_from_itself`); the focus after the editor: `clients/tui/src/actions.rs` (`a_clean_return_from_a_new_drafts_editor_puts_the_keyboard_back_on_the_list`)
- Status: routed (P5-U6, and P5-U10d-I for the hit with no row); GUI shipped (M3, #0131)
- Note: the forward carries the original attachments, which the GUI must reproduce rather than dropping.
  A forward of a server-only hit carries the server copy's parts: `draft.forward` takes the hit as its source and the daemon builds the forward from the server's copy, ingesting nothing (PERSO-155), where `draft.create_from_message`, which a reply to a hit still goes through, takes none.
  P5-U6 routed the TUI's two forward keys through it and gave the method `headers`, the compose wizard's override of the recipients and the subject it collected before the draft existed.
- Note: as after `e` (DFT-07), an editor that returns cleanly gives the keyboard back to the list in both clients, the TUI's `cf` from the headers or body pane it was pressed in; a failed editor keeps the focus, and the search overlay's `w` leaves the focus under the overlay alone (PERSO-129).
- Note: a forward as attachment (PERSO-174) carries the source as one `<date>_<subject>.eml` part, labelled `message/rfc822` with `7bit` or `8bit`, instead of its parts: `mp draft forward --as-attachment`, the TUI's `cF` in the list and in the search overlay, and the desktop's `cF`, reader toolbar button and palette entry "Forward as attachment (.eml)", the desktop's through the forward wizard titled "Forward as attachment" for a stored message, all calling `draft.forward` with `as_attachment: true`.
  The `.eml` is `message.materialise_eml`'s bytes, so a Graph row is fetched from the server first; a server-only hit has no row and is `draft.forward`'s `source: {hit: {message_id, mailbox}}`, whose `.eml` the daemon downloads without ingesting it, and whose forward it builds from those bytes (the desktop's `draft_forward` with a hit `source`).
  The body is Outlook's, the signature alone (`mp_core::draft::ATTACHED_FORWARD_BODY`).
  A server whose EHLO offers no `8BITMIME` gets an `8bit` part as base64 `application/octet-stream` under the same name: lettre refuses the 8bit bytes before `MAIL FROM`, so the send retries once with the 7bit bytes and nothing goes out twice.
  Validation: `tests/daemon_eml_export.rs` (with `a_server_search_hit_forwards_as_attachment`), `src/send.rs` (`an_eml_with_long_8bit_lines_goes_8bit_byte_for_byte`, `an_eml_with_a_line_over_998_octets_goes_as_an_octet_stream`, `a_server_without_8bitmime_gets_the_eml_as_7bit_exactly_once`), `src/tui_tests/actions_store.rs` (`cf_and_cf_upper_open_the_forward_wizard_with_and_without_the_eml`, `the_search_overlays_te_exports_a_server_only_hits_eml`), `clients/tui/src/commands.rs` (`a_forward_as_attachment_is_draft_forward_with_as_attachment`, `a_hit_with_no_row_forwards_through_its_message_id`), `tests/daemon_eml_export.rs` (`a_server_search_hit_forwards_inline_with_the_wizards_headers`), `clients/desktop/src-tauri/src/commands.rs` (`a_server_only_hit_forwards_inline_with_the_wizards_headers`), `clients/desktop/src/keymap/keymap.test.tsx` (`cF forwards as attachment through the same wizard, draft_forward with as_attachment (PERSO-174)`), `clients/desktop/src-tauri/src/commands.rs` (`a_forward_as_attachment_carries_the_eml_instead_of_the_parts`).

### DFT-10 Compose wizard for new and forwarded mail

- Classification: GUI parity
- Source anchor: the compose wizard variants in `clients/tui/src/app/types.rs`, `clients/tui/src/ui/compose.rs`
- Daemon surface: `draft.create` with `headers`, `body` and `signature` or `no_signature`, `draft.forward` with `headers`, `signature.list`, `signature.read`, `signature.create`, `contact.search` for the recipient completion; the wizard itself is client-side
- GUI location: clients/desktop: `ComposeWizard`, a dialog opened by `cn` ("New draft") and `cf` ("Forward"), with To, Cc, Bcc and Subject, a Signature select, an inline Body for a new draft, which skips the editor when it is filled, as in the TUI, Enter to the next field, Cmd+Enter or Ctrl+Enter to submit and Escape to cancel; it needs one recipient, as the TUI's does (M3, #0131; shell.md, "The wizard")
- Validation: TUI golden frames; `clients/desktop/src/components/compose/compose.test.tsx` (`has the TUI's fields, the default signature preselected, and a none option`, `Enter moves to the next field, and Cmd+Enter creates the draft and opens it in the editor`, `refuses a draft with no recipient, as the TUI does, and stays open`, `Escape cancels and writes nothing`), `clients/desktop/src/components/shell/a11y.test.tsx` (`names the new-draft wizard, starts it in To, and keeps Tab inside it`), `clients/desktop/src-tauri/src/fixture.rs` (`a_created_draft_records_the_signature_it_was_asked_for`, the `signature:` field the daemon writes for a named signature)
- Status: routed (P5-U6) for its forward mode and since the daemon leftovers' TUI follow-up (2026-10-22) for its new mode, which wrote the draft file itself until then; GUI shipped (M3, #0131), with the inline body since `draft.create` took `body` and `headers` (#0131, "Daemon gaps closed")
- Note: an inline body field, a signature picker, and a submit chord; the overlay-internal keys go into `docs/baselines/pre-daemon/manual-keys.md`, the P0-U2 inventory (`ANO-2`).

### DFT-11 Edit the recipients of an existing draft

- Classification: GUI parity
- Source anchor: TUI `ce` in the drafts mailbox (`clients/tui/src/app/keymap.rs:1330`)
- Daemon surface: `draft.set_headers`, which rewrites the fields it names and re-splices the signature block when asked
- GUI location: clients/desktop: `ce` in Drafts, the palette and the draft preview's Edit recipients open the "Edit recipients" dialog filled from the listed draft row, Bcc included, and its submit calls `draft_set_recipients`, which is `draft.set_headers` with the subject left out when it did not change (M3, #0131; shell.md, "The recipients dialog")
- Validation: TUI golden frames; `edit_recipients_rewrites_the_headers_through_the_daemon` (`src/tui_tests/actions_store.rs`), `a_header_edit_asks_the_daemon_for_the_fields_and_the_resplice` (`clients/tui/src/actions.rs`); `tests/daemon_gui_gaps.rs` (`a_drafts_headers_are_rewritten_by_the_daemon`); `clients/desktop/src/keymap/keymap.test.tsx` (`ce opens the recipients dialog filled from the listed draft, Bcc included`), `clients/desktop/src/components/compose/compose.test.tsx` (`rewrites the recipients and keeps the subject when it did not change`), `clients/desktop/src-tauri/src/commands.rs` (`set_recipients_rewrites_the_header_and_keeps_the_body`)
- Status: GUI shipped (M3, #0131) for the recipients and the subject; the dialog has no signature select, so it never re-splices the signature the TUI's `ce` re-splices when it changed
- Note: neither client writes the file: both call `draft.set_headers`, and the TUI's `ce` passes `splice_signature` when the wizard's signature changed.
  The write is the daemon's, so a mirrored draft's header edit is pushed like any other change to the file (#0143).

### DFT-12 Watch draft files and refresh the derived index after an external edit

- Classification: GUI parity
- Source anchor: implicit workflow, no command; the drafts index refresh in `clients/tui/src/`
- Daemon surface: daemon-owned watcher emitting `state.event`, plus `draft.list`'s fresh directory scan
- GUI location: clients/desktop: a save in the editor reaches the Drafts list as `draft.changed`, which re-reads it with the editing banner kept, and a save that breaks the frontmatter as `draft.invalid`, which turns the row `invalid` and keeps it selected; no action reloads anything itself (M3, #0131; shell.md, "Compose")
- Validation: `tests/daemon_draft_watch.rs`, `tests/daemon_draft_index_slice.rs`; `clients/desktop/src/app/events.test.tsx` (`a draft.changed from the editor re-reads the Drafts list and keeps the editing banner`, `a draft.invalid from the editor turns the row invalid and keeps it selected`), `clients/desktop/src-tauri/src/commands.rs` (`an_editor_save_publishes_draft_changed_and_leaves_the_row_in_place`), `clients/desktop/src-tauri/src/fixture.rs` (`a_broken_draft_is_published_invalid_skipped_and_refused`)
- Status: routed (P3b-U10 served it, P5-U10d-I dropped the client's poll); GUI shipped (M3, #0131)
- Note: the mechanism that keeps the GUI correct while Neovim writes the file.
  The daemon has watched every configured account's drafts directory since P3b-U10 and `draft.list` answers from a directory scan, so the client's one-second fingerprint poll and its three `store::drafts::refresh_account` calls needed no method to replace them; P5-U10d-I deleted all four and reduced `draft.changed`, `draft.invalid` and `state.remove` of a `draft:` resource into the invalidate-and-reload the poll made.
  The store's `drafts` table survives as the daemon's own, refreshed on every `mailbox.list` for the sidebar count, which is the one thing that reads it.

## Attachments

### DFT-13 Mirror drafts to the server Drafts folder

- Classification: daemon behaviour, shown in both clients
- Source anchor: `src/draft_mirror/` (push, delete, the owed-push scan, the Graph folder), `src/graph/drafts.rs`, `src/store/draft_sync.rs`, `src/store/graph_draft_versions.rs`, the watcher's `MirrorState` in `src/daemon/watch.rs`; PERSO-139
- Daemon surface: no method; the `server` member `{state, synced_at}` of a snapshot draft row, a `draft.changed` payload and a `draft.list` row, and the queued `push_draft` and `delete_draft` ops of the account's mutation drain
- GUI location: clients/desktop: a Drafts row shows a `synced`, `pending`, `conflict` or `failed` badge and names it in the row's accessible name; a draft that is not mirrored shows none; TUI: the Drafts list leads a mirrored row with a cloud, upload, fork or bolt glyph, and the header pane's Date line reads `[draft, synced]`
- Validation: `src/draft_mirror/tests.rs` (the push, the replace, the owed-push scan, the delete, the drain and its failure, and the reconcile: `a_lost_row_is_recovered_from_the_copy_that_is_the_file`, `an_outlook_edit_is_pulled_above_the_quote_and_demotes_an_approval`, `an_edit_on_both_sides_keeps_the_local_text_as_a_conflict_copy`, `a_copy_gone_elsewhere_retires_the_draft`, `an_apple_mail_edit_under_a_new_message_id_is_relinked`, `a_draft_from_the_other_machine_is_imported_under_its_id`, `a_retired_drafts_copy_is_deleted_and_a_hand_removed_one_is_kept`, `a_crash_between_append_and_delete_leaves_one_copy_after_the_reconcile`, `a_draft_started_in_outlook_is_imported_as_a_markdown_file`, `a_foreign_reply_keeps_its_quote_below_a_marker`, and on Graph `a_graph_draft_is_created_in_drafts_and_an_edit_replaces_its_copy`, `an_outlook_edit_in_place_of_a_graph_draft_is_pulled`, `two_machines_sending_one_graph_draft_send_it_once`), `src/draft_mirror/graph_folder.rs`, `crates/mp-core/src/parse.rs` (`a_foreign_drafts_html_converts_to_draft_markdown`, `the_reply_boundary_is_the_first_quote_wrapper`, `embedded_html_loses_its_carrier_comments`), `tests/daemon_draft_watch.rs` (`a_draft_is_described_again_with_its_server_state_once_the_mirror_is_read`, `conflicts_failures_and_a_switched_off_mirror_have_their_own_states`); `clients/tui/src/ui/list.rs` (`a_mirrored_draft_shows_its_server_state`), `clients/tui/src/ui/headers.rs` (`a_mirrored_drafts_date_line_names_its_server_state`), `clients/tui/src/app/types.rs` (`a_listed_drafts_server_state_reaches_its_row`); `clients/desktop/src/components/list/draftRow.test.tsx`
- Status: daemon and both clients shipped (#0143 steps 2 to 6: the push, the delete of the copy after a send to every recipient and after a discard, and the reconcile after every sync with its pull, conflict copy, retirement, row recovery, and the import of a draft mp pushed elsewhere or started in another client); the Graph half (step 7, PERSO-182) is built and verified offline against a fake Graph mailbox, its live checks owed
- Note: `[accounts.drafts] mirror = false` keeps an account's drafts local, on IMAP and Graph alike.

### ATT-01 Open a received message's attachment in the default application

- Classification: GUI parity
- Source anchor: `mp attachment open <selector> [--mailbox]` (`src/main.rs`), TUI `to`, search overlay `o`
- Daemon surface: `message.attachments` for the parts (PERSO-222), then `message.materialise_attachment`, one call per part, opened client-side through `parse::open_file_with_system`
- GUI location: clients/desktop: `to` from the list or the reader opens a message's only part at once and picks among several in the "Open attachment" dialog, and each entry of the reader's attachment list has an Open button; `attachment_open` hands the daemon's file to the system opener and says "Opened: <name>" (M3, #0131; reader.md, "Attachments")
- Validation: `tests/cli_selector_contract.rs`, `tests/daemon_mutation_slice.rs`, `tests/daemon_message_attachments.rs`; `the_cursor_row_materialises_its_blobs_into_daemon_handles` (`src/tui_tests/actions_store.rs`), `the_parts_are_the_listings_order_materialised_by_their_own_index` (`clients/tui/src/commands.rs`); `clients/desktop/src/components/reader/reader.test.tsx` (`to and ts list the parts through message_attachments, in the daemon's order, and open and save each by its own part (PERSO-222)`, `opens a part with the system opener and saves one into the directory the dialog names`, `to opens one attachment at once and picks among several; ts saves the checked parts`, `says No attachments for a message without any`), `clients/desktop/src-tauri/src/attachments.rs` (`open_materialises_the_part_and_hands_the_daemons_file_to_the_opener`)
- Status: routed (P5-U6); GUI shipped (M3, #0131)
- Note: the printed path is the one row of the slice that is not byte-identical to the pre-daemon binary and cannot be: a materialised file lives under `<data_dir>/runtime/handles/<handle>/` with a lifetime attached, rather than in the client's own temp directory. The handle is deliberately not released, because the viewer just launched is holding the file.

### ATT-02 Save a received message's attachments into a client-named directory

- Classification: GUI parity
- Source anchor: `mp attachment save <selector> [-o dir] [--mailbox]`, the option at `src/main.rs:301` and the handler in `src/main.rs`
- Daemon surface: `message.attachments` for the parts (PERSO-222), then `message.materialise_attachment`, one call per part, plus a client-side copy into the destination and a `message.release_handle` per part
- GUI location: clients/desktop: `ts` from the list or the reader, or a Save button in the reader's attachment list, opens the Save dialog with a checkbox per part and a Directory field that starts at `~/Downloads` and then offers the last directory used; `attachment_save` copies with the `_1` rule and releases each handle (M3, #0131; reader.md, "Attachments")
- Validation: `tests/cli_selector_contract.rs`, `tests/daemon_mutation_slice.rs`; `clients/desktop/src/components/reader/reader.test.tsx` (`opens a part with the system opener and saves one into the directory the dialog names`, `Browse picks the directory natively, written with ~, and a closed or missing picker leaves the field`, `keeps the Save dialog open on a relative directory, and offers the last directory used next`), `clients/desktop/src-tauri/src/attachments.rs` (`save_applies_the_underscore_rule_and_releases_each_handle`, `the_save_directory_expands_home_and_refuses_a_relative_path_or_a_file`)
- Status: routed (P4-U8); GUI shipped (M3, #0131) with a typed directory, which Browse fills from the native folder picker (`tauri-plugin-dialog`); `ts` on a draft saves nothing and says its files are already on disk
- Note: the destination defaults to the current directory and only the client knows what that means (`ANO-15`), so the client resolves it twice over: the absolute form anchors the writes, and the spelling the user typed is what the `✓` lines print. The result is a permanent user artifact rather than a daemon-owned handle with a lifetime, which is what separates this entry from `ATT-01`, `ATT-04`, and `ATT-05`. The daemon never renames a part, so the `_1` rule for two parts sharing a name is applied client-side, within one call.

### ATT-06 Export a received message as its RFC 822 file

- Classification: GUI parity
- Source anchor: `mp mail export <selector> [-o dir] [--mailbox]` (`src/main.rs`), TUI `te` (`clients/tui/src/app/keymap.rs`)
- Daemon surface: `message.materialise_eml`, plus a client-side copy into the destination; the CLI and the desktop release the handle, the TUI leaves it to its lifetime as its `ts` does
- GUI location: clients/desktop: `te` from the list or the reader, the reader toolbar's Export .eml, or the palette's "Export message as .eml", opens the "Export message" dialog with the Save dialog's Directory field, Browse and last directory; `message_export` copies with the `_1` rule and releases the handle (PERSO-174; reader.md, "Attachments")
- Validation: `tests/daemon_eml_export.rs` (with `a_server_search_hit_is_exported_through_its_message_id`); `crates/mp-core/src/parse.rs` (`a_long_cjk_or_emoji_subject_is_cut_by_bytes_on_a_char_boundary`); `src/tui_tests/actions_store.rs` (`te_hands_the_messages_eml_to_the_directory_picker`, `the_search_overlays_te_exports_a_server_only_hits_eml`), `clients/tui/src/commands.rs` (`the_eml_is_the_file_message_materialise_eml_wrote`); `clients/desktop/src/components/reader/reader.test.tsx` (`te exports the message as its .eml into the directory the Export dialog names, the Save dialog's last (PERSO-174)`, `the toolbar's Export .eml and Forward as attachment run te and cF on the open message (PERSO-174)`), `clients/desktop/src/keymap/keymap.test.tsx` (`te on a server-only hit exports the server's .eml through message_export's hit source, without a fetch (PERSO-174)`), `clients/desktop/src-tauri/src/attachments.rs` (`export_copies_the_messages_eml_and_releases_its_handle`, `a_server_only_hit_exports_through_its_message_id`)
- Status: routed (PERSO-174); GUI shipped (PERSO-174)
- Note: the bytes are the row's stored `raw` blob, which every IMAP ingest writes; a row without one, every Graph row, is answered from the server (`$value`, or `BODY.PEEK[]` by `Message-ID`), so the call waits as long as a server query.
  The file is named `<YYYY-MM-DD>_<subject>.eml` by `mp_core::parse::eml_name`, the subject cut by bytes on a char boundary as an attachment's name is.
  As in `ATT-02`, the destination is the client's to name and the result is a permanent user artifact; a draft has no message to export and says it is a file already, and a server-only hit is `message.materialise_eml`'s `hit: {message_id, mailbox}`, downloaded from the server and not ingested (the desktop's `message_export` with a hit `source`).

### ATT-03 Attach a file to a draft

- Classification: GUI parity
- Source anchor: TUI `ta` in the drafts mailbox (`clients/tui/src/app/keymap.rs:1342`), `resolve_attachment_paths` (`src/send.rs:1964`)
- Daemon surface: `draft.attach` with an absolute path
- GUI location: clients/desktop: `ta` in Drafts, the palette or the draft preview's Attach file open the "Attach file" dialog, whose File field takes an absolute or `~` path; `draft_attach` appends it through the daemon's `draft.attach`, and the preview's attachment list removes an entry with `draft_attachment_remove` over `draft.detach` (M3, #0131; reader.md, "Drafts and server-only hits")
- Validation: `tests/draft_integration.rs`; `clients/desktop/src/components/compose/compose.test.tsx` (`ta opens the path dialog, which keeps a missing file open and attaches an existing one`, `Browse attaches a file the native picker chose, under ~ as the draft keeps it, and a path outside home as picked`, `the preview lists the entries in order, opens one, flags a missing one and removes one`), `clients/desktop/src-tauri/src/attachments.rs` (`attach_appends_in_order_refuses_duplicates_and_missing_files_and_remove_rewrites`, `a_draft_entry_resolves_as_the_send_path_resolves_it`)
- Status: GUI shipped (M3, #0131) with a typed path, which Browse fills from the native file picker (`tauri-plugin-dialog`), under the home directory as `~/…`
- Note: appends to the `attachments:` frontmatter list and verifies the path at the prompt, so the GUI file picker applies the same verification.
  The daemon serves `draft.attach`, `draft.attachments` and `draft.detach` since #0131 ("Daemon gaps closed"), which the desktop calls, and the TUI's `ta` calls `draft.attach` since the daemon leftovers' TUI follow-up (2026-10-22) instead of rewriting the file itself.
- Accepted divergence (P4-U15 review): a relative entry resolves against **the draft file's own directory**, where the pre-daemon binary resolved it against the sending process's working directory. No attachment path crosses the wire - `send.draft` carries a selector and the daemon reads the draft itself - so the client has nothing to rewrite, and the daemon's cwd is whichever directory happened to start it (`daemon::lifecycle::spawn_detached` sets no `current_dir`). The draft's directory is the one anchor both processes agree on; `send::resolve_attachment_paths` takes it explicitly and reads no `current_dir()`. Pinned by `tests/daemon_send_attachments.rs` and the unit rows in `src/send.rs` and `tests/daemon_autostart.rs`. The `Attachment not found` warning of `mp draft validate` and the send preview checks the same anchor through `draft::validate_draft` (PERSO-215), pinned by `tests/daemon_draft_slice.rs` (`validate_and_preview_find_a_relative_attachment_beside_the_draft`); `send::resolve_attachment_paths` resolves each entry through the same `draft::resolve_attachment_entry`, so validate and send agree on a padded entry such as `"report.pdf "` too (`validate_and_send_agree_on_an_entry_with_a_trailing_space` in `src/send.rs`). An entry empty after trimming (`- ""`, `- " "`) resolves to no path rather than to the draft's directory: the send refuses the draft, `mp draft validate` and the send preview warn `Attachment entry is empty`, the drafts mirror's server copy leaves it out, and `draft.attachments` lists it with an empty path as missing (PERSO-215; `an_empty_attachment_entry_refuses_the_send_naming_it`, `validate_and_preview_warn_about_an_empty_attachment_entry`, `a_server_copy_skips_an_empty_attachment_entry`). A `~`-relative or absolute entry is unaffected, which is what the TUI's attach prompt stores.

### ATT-04 Open a draft's own attachment

- Classification: GUI parity
- Source anchor: `src/selector.rs`
- Daemon surface: `draft.materialize_attachment`, opened client-side
- GUI location: clients/desktop: `to` on a draft opens its one file or picks among several, a folder entry offering the files inside it, and the draft preview's attachment list has an Open button per entry, disabled with a "missing" badge when nothing is there to send, a folder entry marked as one with its file count and opening the picker over its files; `draft_attachment_open` opens with the system opener the path `draft.attachments` resolved, or for a folder entry one of the `files` it lists (M3, #0131, PERSO-215; reader.md, "Drafts and server-only hits")
- Validation: `tests/cli_selector_contract.rs`; `clients/desktop/src/components/compose/compose.test.tsx` (`to on a draft picks among its files; ta outside Drafts and ts on a draft say why not`, `the preview lists the entries in order, opens one, flags a missing one and removes one`)
- Status: GUI shipped (M3, #0131)
- Note: `draft.materialize_attachment` is not served; a draft's file is already on disk, so the desktop opens the path the frontmatter lists, resolved as the send path resolves it.
  `draft.attachments` answers per entry whether it is a `folder` and the `files` its send attaches, expanded by `draft::attachment_entry_files`, the expansion `send::resolve_attachment_paths` uses: trimmed, a relative entry beside the draft file, a folder as the regular files directly inside it (PERSO-215; `draft_attachments_names_a_folder_and_the_files_each_entry_sends` in `tests/daemon_gui_gaps.rs`).
  The TUI's `o` on a draft and the desktop's `to` both open those `files` and name an entry with none, a missing file, an empty folder or an entry empty after trimming, as missing (`o_on_a_draft_opens_the_files_beside_the_draft_its_send_attaches` in `clients/tui/src/actions.rs`; `offers a folder entry as the files the daemon lists inside it` in `clients/desktop/src/app/attachments.test.ts`).

### ATT-05 Open a message's HTML part in the browser

- Classification: GUI parity
- Source anchor: TUI `tb` (`clients/tui/src/app/keymap.rs:1126`), search overlay `b`
- Daemon surface: `message.materialise_html`, opened client-side through `parse::open_file_with_system`; on a Drafts row `draft.html`, the HTML part the send would build, which the TUI and the desktop write to a file and open the same way, and which the desktop's `mpmsg` scheme also serves to the reader frame (PERSO-136)
- GUI location: clients/desktop: `tb`, the reader toolbar's Open in browser and the palette hand the daemon's rendition to the default browser through `html_open`, a server-only hit's markup through `hit_html_open`, which writes it with the charset and the CSP into the app cache, and on a draft in Drafts the HTML the send would build through `draft_html_open`, `draft.html` written into the same cache as `renditions/draft-<id>/message.html`; the draft preview opens on the Markdown body in either reader mode, and `tt` toggles it with that HTML in the sandboxed reader frame on `mpmsg://localhost/<account>/drafts/<id>`, without touching the stored mode (M3, #0131, PERSO-136; reader.md, "The browser rendition", "Drafts and server-only hits")
- Validation: unit tests in `src/parse.rs` for the companion document; `the_browser_gets_the_html_blob_written_to_a_file`, `the_browser_rendition_inlines_cid_images_as_data_uris`, `tb_on_a_drafts_row_opens_the_html_the_send_would_build`, `tb_on_a_vanished_draft_says_the_preview_failed` and `the_search_overlays_b_on_a_hit_without_html_says_so_on_the_overlays_line` (`src/tui_tests/actions_store.rs`); `tests/daemon_draft_html.rs` for `draft.html`; `clients/desktop/src/components/reader/reader.test.tsx` (`tb and the toolbar open the daemon's rendition in the browser, and a message without markup says so`, `opens the hit's own markup in the browser, and one with none has no button`), `clients/desktop/src-tauri/src/attachments.rs` (`html_opens_the_daemons_rendition_and_a_message_without_markup_is_none`, `a_hit_rendition_carries_the_charset_and_the_csp_and_opens`, `a_drafts_send_rendition_is_written_per_draft_and_opened`, `a_draft_id_names_one_directory_under_the_renditions`), `clients/desktop/src-tauri/src/reader.rs` (`a_draft_path_parses_into_an_account_and_an_id`, `a_draft_is_served_as_its_send_rendition_with_the_bridge`), `clients/desktop/src/app/attachments.test.ts` (`opens the HTML the send would build, through draft_html_open`, `a refused draft.html says why on the activity line and opens nothing`, `a draft that does not parse asks for the editor and calls nothing`), `clients/desktop/src/components/reader/readerMode.test.tsx` (`a draft opens on its Markdown in html mode, tt shows the send's HTML in the frame, tt again the Markdown, and nothing is stored`, `a save of the draft reloads the frame while it is shown`, `another draft and back opens on the Markdown again, and a message keeps the html default`), `clients/desktop/src/components/compose/compose.test.tsx` (`shows the headers, the status, the validation and the body of the selected draft`)
- Status: routed (P5-U6); GUI shipped (M3, #0131) for a received message and a server-only hit; a draft's rendition shipped in both clients (PERSO-136), in the desktop also as the draft preview's `tt` view
- Note: the daemon writes the rendition rather than the markup: the charset meta, the CSP tag and the `cid:` inlining are three #0037 fixes, and serving unhardened markup through a new door would undo them.
  A message whose sender wrote no markup is `-32602`, which the client renders as its "No HTML version available" line and not as an error; in the TUI's search overlay that line, like "Opened in browser", is the overlay's own, since the overlay hides the status line (PERSO-216).
  The file lands in a handle directory with a lifetime, where the TUI wrote it into the row's own materialisation directory; the handle is deliberately not released, because the browser just launched is holding it (`ATT-01`'s rule).

## Sending, outbox, and the undo hold

### SND-01 Send one approved draft

- Classification: GUI parity
- Source anchor: `mp draft send <selector> [-y]`, `src/main.rs`, `src/send.rs`
- Daemon surface: `send.draft`
- GUI location: clients/desktop: `x` on an approved draft asks "Send this email?" with "To: <to> - <subject>", and its OK calls `send_draft` with `hold: true`, awaited as the operation kind `send`; the hold card or a notice then says how it ended (M3, #0131; shell.md, "Send")
- Validation: `tests/outbox_integration.rs`, `tests/mime_oracle_integration.rs`, `tests/daemon_send_slice.rs`; `clients/desktop/src/keymap/keymap.test.tsx` (`x on an approved draft asks Send this email?, sends the cursor draft only, and leaves the marks`), `clients/desktop/src/components/mutations/mutation-ui.test.tsx` (`with no hold, the outcome is a notice: Sent in the status region, Failed as an alert`), `clients/desktop/src-tauri/src/commands.rs` (`an_approved_draft_is_sent_without_a_second_approve`), `clients/desktop/src-tauri/src/fixture.rs` (`a_held_send_counts_down_then_sends_files_and_settles`, `send_fail_fails_the_operation_and_parks_a_failed_row`)
- Status: routed (P4-U12); GUI shipped (M3, #0131)
- Note: the preview and the `[y/N]` prompt stay in the client, which renders them from `draft.preview`: a daemon has no stdin, and a run without `-y` prints `Cancelled.` and exits 0 without a single `send.*` call.
- Note: a send that reached no server (the lookup, the connect or the TLS handshake failed) settles with `retry_until`, and the outbox sends it on its own for 24 hours after it was queued (PERSO-330); `mp draft send` prints `not sent yet: the outbox retries it on its own, until <minute>, 24 hours after it was queued; mp outbox list shows it` and exits non-zero, the TUI's status line says `Not sent yet: <reason>; the outbox retries it on its own, until ...` as a warning, and the desktop's card or notice `Not sent yet: the outbox retries it on its own, until ...` in the partial tone (`crates/mp-client/src/format.rs` `a_send_the_outbox_retries_says_it_is_not_sent_yet`, `src/tui_tests/commands.rs` `a_send_that_reached_no_server_lands_as_not_sent_yet`, `clients/desktop/src/app/reducer.test.ts` `a send that reached no server says it is not sent yet and until when the outbox retries it`).

### SND-02 Send every approved draft of one account or of all accounts

- Classification: GUI parity
- Source anchor: `mp draft send-approved [-y] [--all-accounts]` (`src/main.rs`), TUI `cX` (`clients/tui/src/app/keymap.rs:1380`)
- Daemon surface: `send.approved`
- GUI location: clients/desktop: `cX` in Drafts and the palette ask "Send all approved emails?" with "In <mailbox label>", and the OK calls `send_approved` with `hold: true` for the selected account, awaited as the operation kind `send_approved`; the end says "Sent N, failed M" or "No approved emails found" (M3, #0131; shell.md, "Send")
- Validation: `tests/outbox_integration.rs`, `tests/daemon_send_slice.rs`; `clients/desktop/src/keymap/keymap.test.tsx` (`cX is Drafts only, and in Drafts sends every approved draft of the account`), `clients/desktop/src/app/reducer.test.ts` (`a batch says Sent N, failed M with its failures as an alert`), `clients/desktop/src-tauri/src/commands.rs` (`send_approved_is_awaited_as_send_approved`), `clients/desktop/src-tauri/src/fixture.rs` (`send_approved_sends_every_approved_draft_behind_one_hold`)
- Status: routed (P5-U6); GUI shipped (M3, #0131) for one account; the `--all-accounts` loop has no GUI path
- Note: `--all-accounts` is a loop in the client over `global_config.accounts` in configuration order, so `send.approved` names one account and a caller that sends `all_accounts` is refused.
  The TUI's `cX` went through it in P5-U6 and derives its line from the settled `{sent, failed}`; an account with neither is the "No approved emails found" the empty scan printed.
  The transport check stays client-side, because its sentence is the key's and the progress line has to say which transport was resolved.

### SND-03 Approve and send the current draft with one key

- Classification: GUI parity
- Source anchor: TUI `x` (`clients/tui/src/app/keymap.rs:706`)
- Daemon surface: `draft.validate`, `draft.approve`, then `send.draft`, in the TUI's `x` as in the desktop's `send_draft` (the TUI validated and approved the file itself until the daemon leftovers' TUI follow-up, 2026-10-22)
- GUI location: clients/desktop: `x` from any pane, or the palette's "Send current draft (approve + send)", on a `draft` status asks "Draft is not approved. Approve and send?", and `send_draft` then validates, approves and sends the cursor draft; a draft being sent refuses `d`, `cA`, `cD`, `e`, `ce` and `x` (M3, #0131; shell.md, "Send")
- Validation: TUI golden frames; `clients/desktop/src/keymap/keymap.test.tsx` (`x on a draft asks the TUI's approve-and-send question, and y sends it with the hold`, `x on received mail says it needs a draft, and n cancels a send`), `clients/desktop/src-tauri/src/commands.rs` (`send_draft_validates_approves_then_sends_with_the_hold`, `a_refused_approve_stops_the_send_with_the_invalid_payload`)
- Status: GUI shipped (M3, #0131)

### SND-04 Undo-send hold with a visible countdown and a cancel key

- Classification: GUI parity
- Source anchor: `email.send_hold_secs` with a 20 second default, resolved daemon-side in `src/daemon/hold.rs`
- Daemon surface: `send.hold_status`, `send.cancel_hold`, `hold: true` on `send.draft` / `send.approved`, and the countdown on `state.event` as `send.hold_started` / `send.hold_tick` / `send.hold_fired` / `send.hold_cancelled`
- GUI location: clients/desktop: each hold is a card in the activity area, "Sending in N s" with the subject, the account, a progress bar and Cancel; `U` cancels the newest held send, as the TUI's does, while `u` stays toggle read (PERSO-447), and the palette has "Cancel the held send" (M2, #0131); `x` and `cX` arm it, and the card of a send this window started says "Sending…" after the fire and then "Sent", "Send cancelled", "Failed: <reason>" or "Partly delivered: …" in an end line mounted empty with the card (M3, #0131; shell.md, "Send")
- Validation: `src/tui_tests/hold.rs`, `tests/daemon_send_hold.rs`, `tests/phase5_undo_send_hold.rs`; contract in ticket #0125 (P6-U1); `clients/desktop/src/components/mutations/mutation-ui.test.tsx` (the "held sends" block), `clients/desktop/src/app/events.test.tsx` (`counts a hold down from its events and cancels it`), `clients/desktop/src/keymap/keymap.test.tsx` (`U cancels a held send while one counts down, and u stays toggle read (PERSO-447)`), `clients/desktop/src-tauri/src/fixture.rs` (`a_simulated_hold_counts_down_and_fires`, `a_cancelled_hold_stops_and_cannot_be_cancelled_twice`, `a_cancelled_send_settles_cancelled_and_leaves_the_draft`), `clients/desktop/src/components/mutations/mutation-ui.test.tsx` (`counts down, says Sending… once fired, then Sent in the status line mounted with the card`, `Cancel on this window's card ends in Send cancelled and frees the draft`), `clients/desktop/src/components/shell/a11y.test.tsx` (`mounts a hold card's end line empty, and the same node takes Sent`)
- Status: routed (P6-U2); GUI shipped (M2, #0131), and armed by the desktop's own sends (M3, #0131)
- Note: the hold is the daemon's, and the TUI keeps only what it renders: the status line, the `U` key and the `App::hold` the events fill.
  `mp draft send` and `mp draft send-approved` bypass it by construction (`ANO-7`), because they pass no `hold` and the parameter defaults to off.
  The daemon owns the window: `hold` is a boolean and `email.send_hold_secs` is resolved daemon-side, so a caller that passes nothing bypasses the hold and `send_hold_secs = 0` fires at once with no countdown published.
  When the last client exits mid-hold the daemon cancels the hold and leaves the draft approved, which is what killing the TUI did before the move; a client that merely closed *its* window while another is connected cancels nothing, because a send is durable.
  The desktop renders the holds any client armed, from the bootstrap's `holds` and the four `send.hold_*` events, with the seconds of the last tick, and since M3 it arms its own, always passing `hold: true`.

### SND-05 Send a calendar invitation

- Classification: GUI parity
- Source anchor: `mp event create` on an account without a server calendar, `--to --cc --summary --start --end|--duration --all-day --zone --location --body|--body-file --uid --sequence --transaction-id -s|--no-signature -y` (PERSO-437), `src/main.rs`, `src/invite.rs`
- Daemon surface: `send.invite`, refused on Microsoft Graph with the reason in the error
- GUI location: clients/desktop: the Calendar view's "New invitation" button and the palette open a form with To, Cc, Subject, Start, End or Duration, Location and Description, which asks for a subject, a start and a recipient before `send_invite` starts `send.invite`, awaited as `send_invite`; on a Graph account the form takes no input and shows the daemon's sentence, read through `invite_refusal` (M4, #0131; shell.md, "New invitation")
- Validation: `tests/imip_integration.rs`, `tests/daemon_send_slice.rs`; `clients/desktop/src/components/calendar/invitation.test.tsx` (`opens from the Calendar view's toolbar in To, sends send_invite and closes; the settle says so`, `asks for a subject, a start and a recipient before any call, and keeps what was typed`, `is disabled on a Graph account with the probe's sentence, from the palette`), `clients/desktop/src/app/invite.test.ts` (`names a partial and an undelivered invitation, a failure and an interruption`), `clients/desktop/src-tauri/src/calendar.rs` (`a_new_invitation_is_checked_for_a_subject_a_start_and_a_recipient_in_that_order`, `send_invite_starts_send_invite_and_passes_a_daemon_refusal_on_as_its_sentence`, `the_graph_probe_answers_the_daemon_sentence_and_starts_nothing`), `clients/desktop/src-tauri/src/fixture.rs` (`send_invite_refuses_in_the_daemon_order_then_files_the_invitation_on_the_agenda`)
- Status: routed (P4-U12); GUI shipped (M4, #0131) as a minimal form with no preview, and the daemon mints the UID, since the form sends none
- Note: start and end accept local time or RFC3339, or a bare date for an all-day event (end the last day, inclusive), duration accepts ISO8601 or the short form, `--uid`/`--sequence` re-send an invitation as an update (#0140), and Graph accounts are refused by `mailypoppins::invite::plan_invite`, which both the client and `send.invite` validate through, so the GUI shows a disabled action with its reason rather than a late failure (`ANO-4`); `send.invite` makes that refusal before it looks at anything else about the invitation; both clients send a `request_id`, the form's own or the CLI's `--transaction-id`, so an invitation whose answer came late is mailed once.
  The client mints the `UID` while it previews and sends it as a parameter, so the UID a user read is the UID that goes out.

### SND-06 Outbox state visibility

- Classification: GUI parity
- Source anchor: `src/outbox.rs`, surfaced as a TUI badge and status entry
- Daemon surface: `state.bootstrap` outbox summary, then `state.event`
- GUI location: clients/desktop: `go`, the palette's "Open outbox" or the sidebar's outbox line open the account's outbox in the list pane, from `outbox_list`, re-read on every `outbox:<account>` invalidation; each row shows its state chip (Queued, Retrying, Failed, Sent, copy owed, Partly delivered), its id, time and Message-ID, and the lines `mp outbox list` indents (M3, #0131; shell.md, "Outbox"); a row the daemon retries because its send never reached the server reads Retrying with its next try and the end of its day, and one it parked once that day was over reads Failed with a note and an alert said once per window (PERSO-330)
- Validation: `tests/outbox_integration.rs`, `tests/daemon_send_slice.rs`; `clients/desktop/src/components/outbox/outbox.test.tsx` (`go opens the selected account's outbox, Escape brings the mailbox back`, `shows each state with its chip, and a partial delivery never as a failure`, `drops every key on the hidden selection, from the list and from the reader`), `clients/desktop/src/app/outbox.test.ts` (`goes stale on an invalidation of its account, and is created by one when never read`), `clients/desktop/src-tauri/src/commands.rs` (`outbox_list_reads_the_listing_and_ever_used`); PERSO-330: `crates/mp-client/src/format.rs` (`a_row_the_outbox_retries_lists_as_retrying_and_one_it_stopped_says_so`), `src/daemon/methods/send.rs` (`a_listed_row_says_when_the_outbox_retries_it_and_when_it_stopped`), `src/daemon/runtime/publish.rs` (`only_moved_outbox_counts_are_committed`), `src/daemon/server.rs` (`a_committed_tick_publishes_the_outbox_counts_its_drains_moved`), `src/tui_tests/events.rs` (`an_outbox_invalidate_says_once_that_the_outbox_stopped_retrying_a_row`, `a_bootstrap_that_counts_a_failed_row_says_a_row_whose_retries_stopped`), `clients/desktop/src/components/outbox/outbox.test.tsx` (`shows a row the daemon retries as retrying, and one it stopped retrying as failed with a notice`), `clients/desktop/src/app/outbox.test.ts` (`labels a row the daemon retries Retrying, which it does not let R retry, and a parked one Failed`, `says once per window that the daemon stopped retrying a row, on the read that shows it parked`, `reads at a bootstrap the outbox of an account whose snapshot counts a failed row, and says a stopped row once`)
- Status: routed (P4-U12) for the `mp outbox list` surface; GUI shipped (M3, #0131); the TUI badge not started, and the TUI says on its status line a row the daemon stopped retrying, read on the `outbox:<account>` invalidation (PERSO-330)
- Note: covers queued, retrying, failed, and partly delivered submissions.
- Note: a row whose draft was edited while it waited is listed as not sent, and one whose draft was edited while its message went out as sent, each with the daemon's sentence (`draft_note`); the desktop says it once per window as an alert and the TUI once per session on its status line (`src/send.rs` `smtp_durability_tests`, `crates/mp-client/src/format.rs` `a_row_whose_draft_was_edited_says_what_became_of_it`, `clients/desktop/src/app/outbox.test.ts`).

### SND-07 Outbox operator actions

- Classification: daemon administration
- Source anchor: `mp outbox list`, `mp outbox retry <id>`, `mp outbox discard <id>`, `src/main.rs`, `src/outbox.rs`, `tests/outbox_integration.rs`
- Daemon surface: `send.outbox_list`, `send.outbox_retry`, `send.outbox_discard`
- GUI location: not required (daemon administration); the desktop's outbox view offers them anyway: `R` or Retry on a `failed` or `sent_pending_append` row and `d` or Discard on any row, each behind a confirmation that warns about a second delivery or names what the discard gives up (M3, #0131; shell.md, "Retry and discard")
- Validation: `tests/outbox_integration.rs`, `tests/daemon_send_slice.rs`; `clients/desktop/src/components/outbox/outbox.test.tsx` (`R retries the cursor row after the warning, and the settle says how it ended`, `R on a row the daemon will not retry names why and asks nothing`, `d discards the cursor row after the warning, and the sidebar line goes with it`, `a refused discard puts the row back and says why`), `clients/desktop/src/app/outbox.test.ts` (`retries only what the daemon admits, and warns about a second delivery`, `names what a discard gives up, for each state`), `clients/desktop/src-tauri/src/commands.rs` (`outbox_retry_is_awaited_as_outbox_retry_and_a_refusal_awaits_nothing`, `outbox_discard_answers_the_row_and_a_second_discard_is_not_found`)
- Status: routed (P4-U12); GUI shipped (M3, #0131)
- Note: a discard of an invitation version some recipient may hold files it locally and keeps the row, out of the listing and the counts, until the next pass files its copy in the server's Sent folder; a second discard or a retry of it is `-32602` (PERSO-304, `tests/outbox_integration.rs` `a_discarded_version_someone_may_hold_is_filed_in_sent_by_the_next_pass`, `tests/daemon_calendar_slice.rs` `a_discarded_update_someone_may_hold_is_the_version_a_later_change_builds_on`).
- Note: deliberately manual, because a submission that died without a verdict may or may not have been delivered, so the desktop asks first and says so in the confirmation rather than retrying on its own.
  The one exception is a send that never reached the server, which nobody can hold: the daemon's drains send it again on their own for 24 hours after it was queued, then park it for these actions (PERSO-330, `tests/outbox_integration.rs` and `src/send/deadline_tests.rs`).
  `send.outbox_retry` is an operation and not a command: it re-arms the row and then drains it against SMTP and IMAP.

### SND-08 Partly delivered submission where a recipient was refused

- Classification: GUI parity for the surfacing
- Source anchor: `src/outbox.rs`, `src/send.rs`
- Daemon surface: `state.event` carrying the partly delivered state
- GUI location: clients/desktop: a send some recipients refused ends "Partly delivered: <address (reason)>, …" on its card, which stays until dismissed, and its outbox row reads Partly delivered with the recipients who never got it (M3, #0131; shell.md, "Send" and "Rows")
- Validation: `tests/outbox_integration.rs`, `tests/daemon_send_slice.rs`; `clients/desktop/src/app/reducer.test.ts` (`a partial delivery reads Partly delivered and names the refused recipients, never a plain failure`), `clients/desktop/src/components/outbox/outbox.test.tsx` (`shows each state with its chip, and a partial delivery never as a failure`), `clients/desktop/src-tauri/src/fixture.rs` (`send_partial_refuses_one_recipient_and_keeps_a_partial_row`)
- Status: routed (P4-U12) for the CLI surface; GUI shipped (M3, #0131); the `state.event` half not started, since the desktop reads the state from the send's outcome and from `send.outbox_list` after an `outbox:<account>` invalidation
- Note: only a human can close this state, and the GUI must not present it as a plain failure.

### SND-09 Sent-copy append after submission

- Classification: GUI parity
- Source anchor: `src/imap_client/sent.rs`
- Daemon surface: daemon-internal, reported on `state.event`
- GUI location: clients/desktop: a `sent_pending_append` row shows in the outbox view as "Sent, copy owed" with the mailbox it is owed to, and Retry files the copy after "File the Sent copy of row N?" (M3, #0131; shell.md, "Rows" and "Retry and discard")
- Validation: `tests/outbox_integration.rs`, `tests/daemon_send_slice.rs`; `clients/desktop/src/app/outbox.test.ts` (`says a retry's outcome in each of the row's ends`), `clients/desktop/src-tauri/src/fixture.rs` (`send_pending_append_owes_the_sent_copy`, `a_retried_pending_append_row_files_its_copy`)
- Status: routed (P4-U12) for the CLI surface; GUI shipped (M3, #0131); the `state.event` half not started, since the desktop reads the state from `send.outbox_list`
- Note: implicit workflow driven on the next startup or sync, which is how the outbox drives itself.

## Sync, offline behaviour, and pending operations

### SYN-01 Quick sync and full sync from a client

- Classification: GUI parity
- Source anchor: TUI `ss` (`clients/tui/src/app/keymap.rs:794`) and `sS` (`clients/tui/src/app/keymap.rs:803`)
- Daemon surface: `sync.quick`, `sync.full` as `operation.*` with progress on `state.event`
- GUI location: clients/desktop: `ss` and `sS`, and the palette's "Quick sync" and "Full sync", start a quick or a full sync of the selected account through `sync_trigger`, and a failed or dropped sync stays as an activity alert (M2, #0131)
- Validation: TUI golden frames; the two methods in `tests/daemon_sync_slice.rs`; `a_refused_sync_is_the_sentence_the_daemon_gave` (`src/tui_tests/commands.rs`) and `the_finished_operation_lands_where_the_poll_landed` (`src/tui_tests/events.rs`); `clients/desktop/src/keymap/keymap.test.tsx` (`ss and sS start a quick and a full sync of the selected account`), `clients/desktop/src/components/palette/palette.test.tsx` (`Toggle flag/star and Quick sync run from the palette`), `clients/desktop/src/app/mutations.test.ts` (`starts a sync and awaits its id, and reports one that did not start`), `clients/desktop/src-tauri/src/commands.rs` (`a_sync_is_awaited_as_a_sync`)
- Status: routed (P5-U6); GUI shipped (M2, #0131)
- Note: both are operations rather than commands, and both are durable: a sync a GUI started keeps running, and stays watchable, from the CLI window beside it. `sync.full` takes no `limit`, because a bounded full pass is a quick pass under another name.
  The TUI's two keys went through them in P5-U6, which also collapsed the client-side IMAP/Graph fork: the daemon's pass body loads whichever configuration the account has, so only the progress line still says which transport it is.
  P5-U8 took the wait off the worker thread: a pass is started by `commands::dispatch` and its finish arrives as an `operation.finished` event, so nothing polls `operation.status` any more.
  A running pass is cancelled through `operation.cancel` in all three clients (PERSO-321): `^C` on `mp sync` (exit 130), `sx` in the TUI, and the desktop's running card "Full sync of <account>…" with Cancel, or its `sx`; each client names only the syncs it started, a pass that joined a tick already running stops that tick in the daemon, whoever started it, and a pass whose tick was stopped that way settles `cancelled` in its own client too; each says "Sync of <account> cancelled: what it already ingested stays, and the next sync goes on from there" (`mp_client::format::sync_cancelled_line`), or that the sync had already ended when the cancel came too late; on an account whose one server is its calendar's (PERSO-318), whose pass has no point to stop at, all three say instead that they stopped waiting and the calendar sync finishes in the daemon (`calendar_sync_cancelled_line`), the desktop reading the account's kind from `account.list`'s `calendar_only` (PERSO-339).
  A pass that ends cancelled, failed or without its end (the connection closed, which `mp sync` and the TUI say at once whether or not a daemon comes back, while the desktop says it when it reconnects to the next daemon and its Rust layer drops the pass, or the next daemon's snapshot found it orphaned) after the daemon announced its stop (`daemon.shutting_down`) says instead "Sync of <account> cut short by the daemon stopping: what it already ingested stays, and the next sync goes on from there" (`sync_cut_by_shutdown_line`) in all three clients, and `mp sync` counts it failed and exits 1 (`a_pass_the_daemon_cancelled_as_it_stopped_says_so_and_fails`, `a_pass_whose_daemon_stopped_and_hung_up_says_it_was_cut_short`, `a_sync_the_daemons_stop_cancelled_says_the_stop_cut_it_short`, `a_sync_that_failed_after_the_daemon_announced_its_stop_says_the_stop_cut_it_short`, `a_sync_orphaned_by_the_daemons_stop_says_the_stop_cut_it_short`, `a_sync_whose_daemon_stopped_and_hung_up_says_the_stop_cut_it_short_once`, and the desktop's `sync-cancel.test.tsx`).
  A pass whose daemon died without announcing its stop (a crash, a kill, a power loss) says "Sync of <account> was dropped: the daemon restarted" in the TUI and the desktop once the next daemon's snapshot finds it gone (PERSO-341), and nothing when the connection comes back to the same daemon, where the pass still runs; the two strings are the TUI's `say_syncs_dropped` and the desktop's `pending.ts` (`a_sync_whose_daemon_died_unannounced_says_it_was_dropped`, `a_sync_whose_connection_came_back_to_the_same_daemon_is_not_dropped`, `a_sync_whose_daemon_announced_its_stop_is_cut_short_and_not_dropped`, `a_daemon_that_died_with_no_sync_running_says_neither_line`, and the desktop's `reducer.test.ts`).
  A pass that joined a tick in flight settles with that tick's outcome, which only the tick's runner publishes (`a_pass_that_joined_another_clients_tick_is_answered_with_its_outcome`); a full sync that finds a quick tick in flight waits for it and runs its own (`a_full_request_waits_out_a_quick_tick_and_then_runs_its_own`), and a full sync or a `mp sync -n` above 100 downloads its bodies in budgeted slices, letting a send in between (`a_full_tick_lets_a_send_in_between_its_slices_and_ends_complete`).
  Validation of the cancel: `ctrl_c_on_mp_sync_cancels_the_pass_and_keeps_what_it_ingested`, `a_cancel_of_a_pass_that_joined_the_watchers_tick_stops_that_tick` and `a_cancel_of_a_pass_that_joined_another_clients_tick_stops_it_for_both` (`tests/daemon_sync_slice.rs`), `a_cancelled_joiner_stops_the_tick_it_joined_for_every_caller` (`src/daemon/runtime/account.rs`), the `sync_run` tests of `src/main.rs` (a cancel that came too late, a `^C` between two accounts, a pass cancelled elsewhere), `clients/tui/src/sync_cancel_tests.rs`, `clients/desktop/src/components/mutations/sync-cancel.test.tsx`; the daemon's stop at the next boundary is `a_sync_cancelled_while_it_runs_stops_before_the_next_mailbox`.
  Quitting the TUI or closing the desktop window leaves a pass running, since both are durable.

### SYN-02 Sync command options

- Classification: CLI automation
- Source anchor: `mp sync [-n | --full] [--mailbox ...] [--dry-run] [--all-accounts]`, `src/main.rs`, `src/sync/engine.rs`
- Daemon surface: `sync.quick` carrying `limit`, `mailbox` and `dry_run`; `sync.full` carrying `mailbox` and `dry_run` for `--full`
- GUI location: not required (CLI automation)
- Validation: `tests/cli_help_snapshot.rs`, `tests/daemon_sync_slice.rs`
- Status: routed (P4-U10); GUI not started
- Note: `--all-accounts` conflicts with `-A` by construction so a cron line cannot silently sync accounts it never named, and that conflict is a contract to preserve (`ANO-9`). `--all-accounts` itself is not on the wire: the client issues one operation per account in configuration order, because the per-account header, the failure denominator and the exit code are all rendering of a per-account result. `mp sync` calls `sync.quick` with `-n`, whose default is the runtime tick's 100, and `mp sync --full` calls `sync.full`, the TUI's `sS` and the desktop app's full sync; `--full` refuses `-n`.

### SYN-03 Watch a mailbox through IMAP IDLE

- Classification: daemon administration
- Source anchor: `mp watch [--mailbox] [--timeout N]` with exit code 2 on timeout, `src/main.rs`, `src/imap_client/watch.rs`, `imap_watch` (`clients/tui/src/helpers.rs:45`)
- Daemon surface: `sync.watch` as a client-scoped operation over the daemon's watcher
- GUI location: not required (daemon administration)
- Validation: manual, requires a live server; validation and narrowing in `tests/daemon_sync_slice.rs`; `tests/tui_daemon_recovery.rs` for the runtime's own watch
- Status: routed (P5-U8); GUI not started
- Note: P5-U8 moved `imap_watch` and the Graph poller out of `clients/tui/src/` and into the account runtime (`src/daemon/runtime/watcher.rs`), so the watch runs once per account beside the engine rather than once per client: a round that sees the mailbox move runs a quick tick and publishes `sync.completed`, and no client holds a server connection of its own any more. `sync.watch` is unchanged and is still the one-shot a `mp watch` asks for.
  The on-demand IDLE connection was **not** built and the narrowing of `mp watch --mailbox` to INBOX is recorded in PERSO-184 (P4-U10 took the route the plan recommends). Both sides carry it: the client warns on stderr and rewrites the mailbox before it calls, and the daemon refuses anything but INBOX with `-32602`. `--timeout N` stays client-side (wait, `operation.cancel`, `ℹ Timed out.`, exit 2), because a daemon-side timer would be a second place that knows about one client's patience.

### SYN-04 Startup refresh, asynchronous store open, and background mailbox load

- Classification: GUI parity
- Source anchor: the `Fetch`, `FetchAccount`, and `LoadMailbox` actions in `clients/tui/src/app/types.rs` (`LoadMailbox` at `clients/tui/src/app/types.rs:1611`)
- Daemon surface: `state.bootstrap` returning zeroed counts for an `opening` account, filled by `state.event`
- GUI location: clients/desktop (M1, #0131 read slice)
- Validation: TUI golden frames; `src/tui_tests/golden_frames_daemon.rs`
- Status: routed (P5-U8); GUI not started
- Note: implicit workflow with no command, and the reason a client shows content before sync completes.
  `LoadMailbox` became `message.list` / `draft.list` in P5-U4, `message.list_stream` / `draft.list` since #0138, and the two fetch arms became `sync.quick` in P5-U6, each still on the worker thread it always had.
  P5-U8 took the wait off those threads: a pass is started by `commands::dispatch` and its finish arrives as an `operation.finished` event, so nothing polls `operation.status` any more.
  Whether an account has a server to auto-fetch from is `account.credentials`' answer, asked on the account's open thread before `mailbox.list` and carried in `BgResult::AccountOpened` (the daemon leftovers' TUI follow-up, 2026-10-22); the TUI loaded each account's IMAP, SMTP and Graph configuration itself before, password and token included.
  The `opening` -> ready transition is still `BgResult::AccountOpened` as well as the bootstrap's, because the store-backed open is what a client with a wedged session has left; the account runtime's readiness reaches the client as an `account.state_changed` beside it, which ends `opening` and recounts the account, the one path left after a resync bootstrap that caught the runtime opening.

### SYN-05 Sync health and error surfacing per account

- Classification: GUI parity
- Source anchor: `crates/mp-core/src/sync_health.rs`
- Daemon surface: `state.bootstrap` `sync_health` (`state`, `reason`, `at`), then `sync.completed` on `state.event`
- GUI location: clients/desktop: a health badge beside each account in the sidebar, which each `sync.completed` updates (M1, #0129), and the reason of a failed sync under the account's mailboxes, as the TUI's sidebar shows it (`components/sidebar/SyncFailure.tsx`)
- Validation: unit tests in `crates/mp-core/src/sync_health.rs`; `clients/tui/src/app/bootstrap.rs` (`a_failed_sync_health_in_the_snapshot_marks_the_account`); `clients/desktop/src/app/reducer.test.ts` (`tracks sync health and account state from events`) and `clients/desktop/src/components/sidebar/syncFailure.test.tsx`
- Status: GUI shipped (M1, #0129)

### SYN-06 Pending operation queue replayed against the server

- Classification: GUI parity
- Source anchor: `src/pending_ops.rs`, `src/ops.rs`
- Daemon surface: `state.event` for queue depth and outcomes; the drains of a `sync.*` pass as `operation.progress`
- GUI location: clients/desktop: the activity area reports each batch the daemon took or refused, a `mutations.rolled_back` as an alert in the TUI's words, and a failed or dropped sync; `ss` and `sS` start a quick or a full sync of the selected account (M2, #0131); the status region shows the queue depth while it is not 0, "3 waiting for the server: 1 in the outbox, 1 sending, 1 change" (M3, #0131; shell.md, "Counts and the queue depth")
- Validation: unit tests in `src/pending_ops.rs`; `clients/desktop/src/app/events.test.tsx` (`brings rows back on a rollback and says so`), `clients/desktop/src/components/mutations/mutation-ui.test.tsx` (the "activity notices" block), `clients/desktop/src/keymap/keymap.test.tsx` (`ss and sS start a quick and a full sync of the selected account`), `clients/desktop/src-tauri/src/fixture.rs` (`a_burst_of_mutations_is_one_drain`, `a_rollback_restores_the_rows_and_says_how_many`), `clients/desktop/src/app/outbox.test.ts` (`counts the queue depth from the outbox, the sends and the pending changes`, `counts a retry of a row the listing already counts as open once, and a failed row's retry as sending`)
- Status: routed (P4-U10) for the sync tick's drains; GUI shipped (M2, #0131) for the outcomes and (M3, #0131) for the queue depth, which counts the queued outbox rows, this window's running sends and retries and its unanswered changes; the daemon publishes no depth of its own pending-operation queue, so a change it took and has not yet replayed is not counted

### SYN-07 Store ingest, reconciliation, and drop-and-rebuild on an unreadable SQLite file

- Classification: diagnostics and maintenance
- Source anchor: `src/ingest.rs`, `src/reconcile.rs`, `src/store/rebuild.rs`, `tests/store_ingest_integration.rs`
- Daemon surface: daemon-internal, reported through `diagnostic.*`
- GUI location: not required (diagnostics and maintenance)
- Validation: `tests/store_ingest_integration.rs`
- Status: not started
- Note: the durable outbox survives a rebuild, which is the invariant this capability must not break.

### SYN-08 Retention garbage collection over cached blobs

- Classification: diagnostics and maintenance
- Source anchor: `mp util gc [--dry-run] [--force] [--all-accounts]`, `src/main.rs`, `src/store/sweep.rs`
- Daemon surface: `diagnostic.store_gc`, for `mp util gc` and for the automatic sweep after every sync alike
- GUI location: not required (diagnostics and maintenance)
- Validation: unit tests in `src/store/sweep.rs`, `tests/daemon_admin_slice.rs` (`mp_store_gc_matches_the_oracle`)
- Status: routed (P4-U14 for `mp util gc`, P4-U15 for the post-sync sweep)
- Note: two safety rules a daemon or GUI port reproduces rather than relaxing (`ANO-5`): the first over-cap run warns and records a marker while the second evicts, and a plan reclaiming more than half the store's blob bytes is refused without `--force`.
  The sweep skips blobs backing a materialized handle a client still holds (`ANO-6`).

### SYN-09 Per-account engine lock

- Classification: daemon administration
- Source anchor: `src/engine_lock.rs`, acquired by `drain_account` (`src/pending_ops.rs:567`) for the mutation queue, by `drain_guarded_at` (`src/outbox.rs:1422`) for the outbox and by `run_sync_guarded_at` (`src/sync/engine.rs`) for the IMAP sync ingest
- Daemon surface: daemon-internal; the account runtime holds it for its lifetime
- GUI location: not required (daemon administration)
- Validation: `tests/outbox_integration.rs`, `tests/engine_lock_ingest.rs`, unit tests in `src/engine_lock.rs`
- Status: not started
- Note: the outbox acquisition is #0116, where a refused drain reports nothing done and opens no session and the holder re-sweeps against a re-read clock.
  Phase 3b (#0122) extended it to the ingest half: `sync::engine::run_sync_guarded` is what `mp sync` and the TUI tick call, a non-holder returns `Ok(None)` before the transport is touched, and both callers report the refusal as information and succeed.
  `run_sync` itself and the Graph loop still take no lock, so `ANO-13` is closed for the IMAP ingest only.
  `run_and_settle` takes no lock either, by design: its op is committed `settling`, out of every drain's reach, instead of holding the engine turn across a server call (PERSO-236).

### SYN-10 Microsoft Graph backend for sync and send

- Classification: GUI parity as a backend variant
- Source anchor: `src/graph.rs`
- Daemon surface: the same `sync.*` and `send.*` families over the Graph backend
- GUI location: clients/desktop (M1 onward, #0131), the same surfaces over a Graph account
- Validation: unit tests in `src/graph.rs`
- Status: not started
- Note: delta cursors replace IMAP UID state, and invitation send is unavailable on this backend as recorded in `SND-05`.

### SYN-11 Offline operation

- Classification: GUI parity
- Source anchor: the store read paths and the draft editing paths, which do not require a server
- Daemon surface: `state.event` carrying connectivity; the GUI reaches this state through events rather than by falling back to direct store access
- GUI location: clients/desktop (M1, #0131 read slice)
- Validation: `tests/cli_read_surface_integration.rs`, which runs offline
- Status: not started

### SYN-12 Body-fetch deadline of a sync pass

- Classification: GUI parity for its surfacing
- Source anchor: `[imap] body_fetch_deadline_secs` (`crates/mp-core/src/config.rs:533`), clamped to 600 at load (`crates/mp-core/src/config.rs:1534`), documented at `website/src/pages/config.astro`; `BODY_CHUNK_SIZE` (`src/imap_client/fetch.rs:651`); `BodyBatch::Done { complete }` (`src/sync/mod.rs:425`); the TUI message at `crates/mp-client/src/format.rs:148`
- Daemon surface: `state.event` progress carrying the deadline stop
- GUI location: clients/desktop (M1, #0131 read slice)
- Validation: unit tests in `src/imap_client/fetch.rs`, `clients/tui/src/helpers.rs`
- Status: routed (P4-U10) for `mp sync`, which passes no deadline; GUI not started
- Note: default 30, `0` unbounded; bodies go out newest-first in chunks of 20 with the deadline checked between chunks and never inside a command, and the first chunk always goes out so an expired deadline still makes progress.
  A deadline stop returns `bodies_complete = false`, which defers the prune and the modseq like any other short pass and resumes on the next tick, and the client reports it as progress rather than failure (#0113).

### SYN-13 Tail drain of the outbox and the mutation queue after the sync body

- Classification: GUI parity for its surfacing
- Source anchor: `run_tick_with_drains` (`src/sync/tick.rs:25`), driven by both TUI tick paths and by `mp sync` (`src/main.rs:1405`); the non-fatal head-drain error at `src/main.rs:1348`
- Daemon surface: one `operation.progress` per phase, its `phase` naming which of the five slots reported
- GUI location: clients/desktop (M1, #0131 read slice)
- Validation: unit tests in `src/sync/tick.rs`; the wordings and the label in `tests/daemon_sync_slice.rs`
- Status: routed (P4-U10); GUI not started
- Note: tail report lines carry an " (after sync)" label so they cannot be read as the head's, and a head-drain error prints a warning and continues instead of aborting the sync; the daemon owns the tick after the cutover, so this ordering and this non-fatal error are contracts (#0114). The label is the client's and is derived from the phase name alone (`Phase::as_str`), so the daemon publishes facts and `mp_client::format` decides the words.

### SYN-14 Per-mailbox non-convergence detector

- Classification: GUI parity for its surfacing
- Source anchor: `NONCONVERGING_PREFIX` (`src/sync/engine.rs:34`) over a `nonconverging:{role}` row in the store's meta table; the `mp sync` line at `src/main.rs:1506`; `NON_CONVERGING_MARKER` (`clients/tui/src/helpers.rs:326`) and the status downgrade in `clients/tui/src/bg.rs:12`
- Daemon surface: `state.event` warning carrying the marker
- GUI location: clients/desktop (M1, #0131 read slice)
- Validation: unit tests in `src/sync/engine.rs`
- Status: not started
- Note: the meta row holds `hash:count:streak` for the pass's UID set and warns at streak 2, at 3, and every tenth thereafter, on a still-zero exit code.
  A truncated, incomplete, reset, dry-run, or given-up pass neither counts nor resets, and the Graph loop has no detector, so a client must not present its absence there as convergence (#0115).

### SYN-15 Outbox drain exclusivity under the engine lock

- Classification: daemon administration
- Source anchor: `drain_guarded` (`src/outbox.rs:1401`) and `drain_guarded_at` (`src/outbox.rs:1414`), `send::drain_account` (`src/send.rs:2197`), `tests/outbox_integration.rs`
- Daemon surface: daemon-internal
- GUI location: not required (daemon administration)
- Validation: `tests/outbox_integration.rs`
- Status: not started
- Note: a drain refused the lock does nothing, opens no session, and is a success rather than an error, and the holder re-sweeps up to four times against a clock re-read per sweep (#0116).

### SYN-16 UIDVALIDITY-reset unbind of unverified rows

- Classification: diagnostics and maintenance
- Source anchor: `unbind_rows_on_uids` (`src/ingest.rs:822`), run after the ingest loop of a pass that reported a reset
- Daemon surface: daemon-internal, reported in the `sync.*` result
- GUI location: not required (diagnostics and maintenance)
- Validation: `tests/store_ingest_integration.rs`, unit tests in `src/ingest.rs`
- Status: not started
- Note: every row still parked on a listed UID the pass did not itself ingest moves to the `-id` sentinel, which frees the UID for the message that now wears it and leaves the row rebindable; rows on UIDs the server does not list are left alone, and recovery completes on the next full sync because the download window is positional and the repaired rows sit below it (#0117).

### SYN-17 Mail hooks: run a command when a matching message arrives

- Classification: CLI automation
- Source anchor: none, new after the migration (#0135); `[[accounts.hooks]]` in `config.toml`, `src/daemon/hooks/`, `src/daemon/runtime/hook_runner.rs`, entry points `mp hooks list`, `mp hooks test` and `mp hooks replay`
- Daemon surface: the account runtime's hook runner, daemon-internal, and `hook.list`, `hook.test` and `hook.replay`
- GUI location: not required (CLI automation)
- Validation: unit tests in `src/daemon/hooks/` (the sender check against spoofed, missing and foreign `Authentication-Results`, the cursor, the run), `tests/daemon_hooks.rs`
- Status: shipped (#0135)
- Note: the sender is authenticated from the receiving server's own topmost `Authentication-Results` with exact domain equality, the cursor lives outside the store in `<account_dir>/hooks-state.json`, and a hook never fires for mail older than itself.

## Contacts

### CON-01 Fuzzy contact search over name and address

- Classification: GUI parity
- Source anchor: `mp contacts search [query] [-n] [--account]` (`src/main.rs`), the TUI contacts view `/`, `src/contacts/matcher.rs`
- Daemon surface: `contact.search`
- GUI location: clients/desktop: `Space c`, the sidebar's Contacts entry and the palette show the Contacts view, the selection account's ranked contacts from `contact_search` in a listbox named "Contacts"; `/` focuses its search field, which asks 150 ms after the typing pauses and drops the answer to a query typed over; beside the list, the cursor contact's details with its first and last seen, the TUI's detail pane (M4, #0131; shell.md, "Contacts")
- Validation: unit tests in `src/contacts/matcher.rs`, `tests/daemon_admin_slice.rs`; `clients/desktop/src/components/contacts/contacts.test.tsx` (`lists the selected account's ranked contacts in a listbox named Contacts, with their counts and scores`, `details the cursor contact as the TUI's pane does, first and last seen as dates`, `/ focuses the search field, typing asks once per pause, and Escape leaves it with the query kept`), `clients/desktop/src/app/contacts.test.ts` (`drops the answer of a query typed over, so the list is asked again for the new one`, `reads an account's list again when the view comes back to it with another query`), `clients/desktop/src-tauri/src/contacts.rs` (`rows_decode_with_the_recipient_quoted_where_the_name_needs_it`), `clients/desktop/src-tauri/src/fixture.rs` (`contact_search_matches_address_and_name_in_score_order_up_to_the_limit`)
- Status: routed (P4-U14); GUI shipped (M4, #0131) with at most 1000 rows per search, where the TUI lists its whole index
- Note: the TUI's Contacts view and its compose wizard's completion read the whole index through one `contact.search` with an empty query, off the UI thread, and rank a typed query over it with `mp_core::contacts::search`; the rows carry `first_seen` and `last_seen`, which the ranking and the detail pane read (the daemon leftovers' TUI follow-up, 2026-10-22, before which the TUI read the cache file).
  Validation: `clients/tui/src/app/keys.rs` (`the_contacts_view_shows_the_daemons_index_and_not_the_cache_file`, `a_refused_implicit_build_is_said_on_the_status_line`), `clients/tui/src/actions.rs` (`a_compose_wizard_completes_from_the_daemon_contact_index`).
  The desktop's details show the same two dates since the tidy-up of 2026-10-22, and both desktop fixtures' rows carry them.

### CON-02 Tab-delimited `email` and `name` output for mutt, aerc, and vim

- Classification: CLI automation
- Source anchor: `mp contacts search --parsable`, `src/main.rs`
- Daemon surface: `contact.search` with the parsable projection
- GUI location: not required (CLI automation)
- Validation: `tests/cli_help_snapshot.rs`, `tests/daemon_admin_slice.rs` (`mp_contacts_search_parsable_is_tab_delimited`)
- Status: routed (P4-U14)
- Note: a stable shape other tools already consume, so the daemon migration must not reformat it (`ANO-8`).
  `contact.search` answers rows named `{address, display_name, sent_to, sent_cc, received, score}`, so the tab-delimited line is a projection of the wire row rather than a translation of it.

### CON-03 Rebuild or refresh the contact index from the local message store

- Classification: GUI parity
- Source anchor: `mp contacts rebuild [--account]` (`src/main.rs`), the TUI contacts view `r`
- Daemon surface: `contact.rebuild` as an `operation.*`
- GUI location: clients/desktop: `r`, the Contacts view's "Rebuild index" and the palette's "Refresh contact index" call `contact_rebuild` for the view's account, awaited as `contact_rebuild`; the header says a rebuild runs, and the settle says the TUI's four notices (M4, #0131; shell.md, "Rebuild")
- Validation: unit tests in `src/contacts/`, `tests/daemon_admin_slice.rs`; `clients/desktop/src/components/contacts/contacts.test.tsx` (`r rebuilds the index with the pending state in the header, then says the TUI's four outcomes`), `clients/desktop/src/app/contacts.test.ts` (`says how many a written index holds, and the cache guard's two refusals with what it kept`, `a failed, a dropped and a refused start each say the refresh failed`), `clients/desktop/src-tauri/src/contacts.rs` (`a_rebuild_is_awaited_as_contact_rebuild`), `clients/desktop/src-tauri/src/session.rs` (`a_contact_rebuild_passes_its_progress_and_settles_as_contact_rebuild`), `clients/desktop/src-tauri/src/fixture.rs` (`rebuild_refused_settles_the_next_rebuild_refused_shrunk_once`)
- Status: routed (P4-U14); GUI shipped (M4, #0131) for the account the view shows
- Note: the all-accounts default of the CLI form is automation, while the single-account refresh is the user-facing capability.
  The loop is the client's, over the configured accounts in configuration order; the method takes one required `account` and no `all_accounts`.
  The TUI's `r` joined it in P5-U10c-I2 (#0126): an `Action::RefreshContacts` starting the same operation, where it walked the store on the UI thread and rendered its verdict in place.

### CON-04 Contact index statistics

- Classification: diagnostics and maintenance
- Source anchor: `mp contacts stats [--account]`, `src/main.rs`
- Daemon surface: `contact.stats`
- GUI location: not required (diagnostics and maintenance)
- Validation: `tests/cli_help_snapshot.rs`, `tests/daemon_admin_slice.rs`
- Status: routed (P4-U14)

### CON-05 Compose to a contact from the contacts view

- Classification: GUI parity
- Source anchor: TUI `Enter` and `n` in the CONTACTS keymap section
- Daemon surface: `draft.create` seeded from the contact
- GUI location: clients/desktop: Enter, `n`, a double-click and the header's "Compose" in the Contacts view open the new-draft wizard with the contact's recipient in To and the focus in Subject (M4, #0131; shell.md, "Contacts", "Keys and actions")
- Validation: TUI golden frames; `clients/desktop/src/components/contacts/contacts.test.tsx` (`Enter and n open the new-draft wizard with the contact in To, a comma name quoted, the focus in Subject`), `clients/desktop/src/keymap/keymap.test.tsx` (`in Contacts c copies and arms no compose prefix, so c then n composes to the contact, and Mail's cn still opens a blank draft`)
- Status: GUI shipped (M4, #0131)

### CON-06 Send a contact as a vCard

- Classification: GUI parity
- Source anchor: TUI `v` in the contacts view (`clients/tui/src/actions.rs`), `crates/mp-core/src/contacts/vcard.rs`, `contact.vcard_draft` in `src/daemon/methods/contact.rs`
- Daemon surface: `contact.vcard_draft` `{account, name, address, display_name}` -> `{draft, vcf}`: the daemon writes the "Contact: <name>" draft with no signature, the `.vcf` under the drafts directory's `_vcards/`, and its attachment (the daemon leftovers, 2026-10-22)
- GUI location: clients/desktop: `v`, the header's "Send vCard" and the palette's "Send contact as vCard" call `contact_vcard_draft`, one `contact.vcard_draft`, then the draft opens in the external editor (M4, #0131; shell.md, "Contacts", "Keys and actions", rust-layer.md, "The contacts")
- Validation: unit tests in `crates/mp-core/src/contacts/vcard.rs`, `tests/daemon_admin_slice.rs` (`contact_vcard_draft_writes_the_draft_and_attaches_the_vcard`); `clients/desktop/src/components/contacts/contacts.test.tsx` (`v writes a vCard draft to the contact and opens it in the editor`), `clients/desktop/src-tauri/src/contacts.rs` (`a_vcard_draft_writes_the_vcf_beside_the_drafts_and_attaches_it_once`, `a_vcard_draft_without_an_address_asks_nothing`)
- Status: routed in the TUI and the desktop (the daemon leftovers, 2026-10-22); GUI shipped (M4, #0131)

### CON-07 Copy a contact's email address

- Classification: GUI parity
- Source anchor: TUI `c` in the CONTACTS keymap section
- Daemon surface: client-side clipboard write
- GUI location: clients/desktop: `c`, the header's "Copy address" and the palette's "Copy email address" copy the contact's address through `copyText` and say "Copied <address>" (M4, #0131; shell.md, "Contacts", "Keys and actions")
- Validation: TUI golden frames; `clients/desktop/src/components/contacts/contacts.test.tsx` (`c copies the address through the clipboard and arms no c family key`)
- Status: GUI shipped (M4, #0131)

### CON-08 Address extraction and frecency ranking from the message store

- Classification: GUI parity
- Source anchor: `src/contacts/extractor.rs`, `src/contacts/rank.rs`, `src/contacts/hooks.rs`
- Daemon surface: daemon-internal, announced as `contact.changed` `{account, contacts}` whenever an index is written: a rebuild, the build a search runs for an account with none, and the bump a sync or a send gives the addresses it saw (the daemon leftovers, 2026-10-22), a send being anything the outbox delivered, a retry and an RSVP included (PERSO-237); a search whose own build the cache guard refused answers the kept index with `rebuild` set
- GUI location: clients/desktop: the Contacts view lists the daemon's ranking in its order, with each row's To, Cc and received counts and a query's match score; a `contact.changed` makes the account's list stale, read again when the view shows it, and a refused build of a search says the cache guard's line as a notice (M4, #0131; shell.md, "Contacts", "Staleness")
- Validation: unit tests in `src/contacts/rank.rs`, `src/contacts/extractor.rs`, `src/daemon/methods/contact.rs` (`a_refused_implicit_build_serves_the_kept_index_and_says_so`), `crates/mp-client/src/format.rs` (`a_refused_build_has_one_line_and_a_written_one_none`), `tests/daemon_admin_slice.rs` (`a_written_rebuild_publishes_contact_changed`); `clients/desktop/src/components/contacts/contacts.test.tsx` (`j, k, G and gg move the cursor, and a contact.changed while hidden reads the list on the next open`), `clients/desktop/src/app/contacts.test.ts` (`a written rebuild says how many, and its contact.changed reads the list again`, `a search whose own build the cache guard refused says so`)
- Status: routed (P4-U14); GUI shipped (M4, #0131); the index-changed event and the refused-build notice since the daemon leftovers (2026-10-22); `mp contacts search` says the notice on stderr, and the TUI, whose Contacts view reads the cache file, reads it again on `contact.changed`
- Note: implicit workflow that keeps the index current as mail arrives.

### CAL-01 Answer a received invitation mail

- Classification: GUI parity
- Source anchor: `mp event respond <selector> accept|tentative|decline [--mailbox] [--comment TEXT] [--no-send-response]` (`src/main.rs`), TUI `tv` in the message context (`open_rsvp_overlay` in `clients/tui/src/app/keys.rs`), `src/invite.rs`
- Daemon surface: `message.invite`, whose `event_id` names the server event an invitation mail stands for on an account with a calendar backend, then `event.respond` as an `operation.*` on that id, else on `imip:<row_id>`; `calendar.rsvp` stays as the iMIP path's own address, and no client calls it
- GUI location: clients/desktop: the reader's invitation card from `invite_get` has Accept, Tentative and Decline, disabled with the TUI's sentence for an invitation that cannot be answered, and says where the answer goes; `tv` from the list or the reader opens the respond choice with a comment and, on a server event, "Send a response to the organizer"; every road calls `event_respond`, awaited as `rsvp`, and the settle says "Replied <response> to <summary>" (M4, #0131, PERSO-200; reader.md, "Invitations", shell.md, "Calendar", "Respond")
- Validation: `tests/cli_calendar.rs` (`mp_invite_still_answers_an_imip_invitation`), `tests/daemon_calendar_slice.rs` (`message_invite_names_the_server_event`, `event_respond_on_an_invitation_mail_sends_the_imip_reply`), `tests/daemon_admin_slice.rs` (`mp_invite_refusals_match_the_oracle`, `calendar_rsvp_refuses_a_graph_account_before_it_looks_at_anything_else`), `tests/imip_integration.rs`; `clients/desktop/src/components/reader/invite.test.tsx` (`shows the event under the header with three enabled replies, and Accept sends and settles`, `answers the server event message.invite names, and says the server calendar tells the organizer`, `tv offers the comment and the send-response choice, sends them, and refuses a comment nobody is told of`, `tv opens the choice: a, t, d pick, j, k and Tab move, Enter sends the choice`), `clients/desktop/src/app/rsvp.test.ts` (`answers a card's server event, else the invitation mail's own`, `names the reasons in the TUI's order and words: not a REQUEST, cancelled, superseded, the user's own; the account is the daemon's call`), `clients/desktop/src-tauri/src/fixture.rs` (`event_respond_refuses_a_silent_imip_answer_then_settles_with_the_answer`, `rsvp_fail_fails_the_next_rsvp_and_parks_a_failed_outbox_row`), `clients/desktop/src-tauri/src/session.rs` (`an_rsvp_settled_by_the_requery_carries_its_kind_and_reply`)
- Status: shipped in the CLI, the TUI and the desktop (PERSO-200), on `event.respond` since then; routed (P5-U6) and GUI shipped (M4, #0131) on `calendar.rsvp` before
- Note: whole-series only in v1, and the target message must carry an `invite.ics` blob.
  On a Graph account whose server calendar holds the invitation's event the answer goes through the server, as Outlook sends it, and `--no-send-response` records it without telling the organizer; every other answer is the iMIP reply over SMTP through the durable outbox, where `send_response: false` is refused because the reply mail is the answer.
  The iMIP path still refuses a Graph account (`ANO-4`) before it examines anything about the selector, so an invitation mail the server calendar does not hold is answered nowhere on Graph.
  The TUI and the desktop keep the client-side guards ahead of the call, to keep the sentences the key has always printed: no invitation, the Sent mailbox's organizer, a server-only hit, then the card's refusal.

### CAL-02 Calendar view in agenda, day and week layouts

- Classification: GUI parity
- Source anchor: `mp calendar view [agenda|day|week] [--on DATE | --from DATE --to DATE] [-A NAME]... [--calendar ID]... [--hidden] [--zone ZONE] [--json]` (`routed_calendar_view` in `src/main.rs`, `src/calendar_cmd.rs`); TUI `a`, `d`, `w`, `h`/`l`, `[`/`]`, `t`, `gt` and `r` in the calendar view (`clients/tui/src/app/calendar.rs`, `clients/tui/src/ui/calendar.rs`)
- Daemon surface: `calendar.view` over a range and a zone, the server cache and the invitation mails merged and deduplicated by `EventKey` (`src/calendar_view.rs`), with `calendar.list` for the calendars' names and colours
- GUI location: clients/desktop: `Space a`, the sidebar's Calendar entry and the palette show the Calendar view, every account's events from `calendar_view` as the agenda (a listbox named "Agenda", the anchor and the 14 days after it), the day grid or the week grid (a listbox named "Day" or "Week", an all-day band over an hour grid, overlapping events side by side), beside the event card; `a`, `d` and `w` or the header's Agenda, Day and Week buttons switch the layout, `h`/`l`, `[`/`]` and Previous and Next move by a day or a week, `t` or Today comes back to today, `gt` focuses "Jump to date", and `r` or Refresh reads the events again (M4, #0131, PERSO-200; shell.md, "Calendar")
- Validation: `tests/cli_calendar.rs` (`calendar_list_view_hide_and_show_through_the_cli`), `tests/daemon_calendar_slice.rs` (`calendar_view_merges_dedups_and_hides`, `a_series_invitation_gives_way_to_the_servers_occurrences`, `a_none_accounts_view_is_its_imip_agenda`, `an_all_day_event_is_placed_in_the_viewers_zone`), unit tests in `src/calendar_view.rs`, `src/calendar_cmd.rs` (`an_agenda_lists_each_event_under_every_day_it_covers`, `a_week_lists_every_day_and_a_day_says_when_it_is_empty`) and `clients/tui/src/app/calendar.rs`, `src/tui_tests/calendar.rs` (`golden_calendar_agenda_two_line_rows`, `golden_calendar_day`, `golden_calendar_week`, `golden_calendar_week_narrow_falls_back_to_the_day`, `the_layouts_ask_calendar_view_for_their_days`); `clients/desktop/src/components/calendar/calendar.test.tsx` (`lists every account's events from calendar_view by day, all-day first, each with its account and calendar`, `the week grid shows Monday to Sunday, the all-day band on top and overlapping events side by side`, `the day grid shows one day, and h and l move it by a day`, `l and h move the agenda by a week, reading the new days`, `r reads the events again and says how many it holds`, `an event that fails to load says so`), `clients/desktop/src/app/calendar.test.ts` (the "days and layouts" and "events on days, the TUI's day_part" blocks), `clients/desktop/src-tauri/src/calendar.rs` (`calendar_view_on_decodes_the_fixture_week_and_follows_a_hidden_calendar`), `clients/desktop/src-tauri/src/fixture.rs` (`the_server_calendar_lists_views_a_range_and_hides_a_calendar`)
- Status: shipped in the CLI, the TUI and the desktop (PERSO-200); the agenda's upcoming and past toggle is gone, since the view shows the days it is moved to, and `t` is today
- Note: the TUI's week falls back to the day grid on a narrow terminal; `calendar.events`, the one-account iMIP agenda this row was built on until PERSO-200, is removed.

### CAL-03 Open an event's invitation source and its mail

- Classification: GUI parity
- Source anchor: TUI `e` in the calendar view and on the event card (`Action::OpenEventSource`), `m` on the event card (`open_event_mail` in `clients/tui/src/app/calendar.rs`)
- Daemon surface: `message.ics` for the invitation mail's `invite.ics` blob, which the client writes to a temp file for the editor session; the event's `source` selector for the mail
- GUI location: clients/desktop: `e` or the palette calls `invite_source_open`, which writes the event's `invite.ics` from `message.ics` into an owner-only file and opens it in the external editor; `m`, the palette's "Open the invitation mail" and the card's "Open mail" show the mail in Mail, its mailbox opened and the mail selected; a server event with no invitation mail says "This event is the server's; no invitation mail stands behind it" (M4, #0131, PERSO-200; shell.md, "Calendar", "The card", "Keys and actions")
- Validation: TUI golden frames, `src/tui_tests/invites.rs` (`the_app_reads_the_card_and_the_blob_through_the_daemon`); `clients/desktop/src/components/calendar/calendar.test.tsx` (`e opens an invitation's invite.ics, and a server event says it has none`, `Open mail shows the invitation mail in Mail`), `clients/desktop/src/app/calendar.test.ts` (`decodes the selector's mailbox segment, so Sent%20Items opens Sent Items, and a malformed escape names none`), `clients/desktop/src-tauri/src/calendar.rs` (`invite_source_open_writes_a_private_file_and_journals_the_editor`, `a_row_without_an_ics_is_not_found_and_opens_nothing`), `clients/desktop/src-tauri/src/fixture.rs` (`message_ics_answers_the_source_in_base64_or_null`)
- Status: routed (P5-U10c-I2) - what `$EDITOR` gets is the row's `invite.ics` blob and not the message (#0052 scope item 10), so the method is the invitation read rather than a rendition; GUI shipped (M4, #0131); Open mail since PERSO-200
- Note: the CLI has no counterpart: `mp event show` prints an invitation mail's event with its `source` selector, which `mp mail show` opens.

### CAL-04 Rebuild the calendar: the reply fold and the server resync

- Classification: diagnostics and maintenance
- Source anchor: `mp calendar rebuild [-A NAME]`, `src/main.rs`, `src/calendar_cmd.rs`, `rebuild_account` in `src/calendar_sync.rs`
- Daemon surface: `calendar.rebuild` as an `operation.*`: it reports what the stored attendee replies resolve on the stored invitations, which writes nothing, and on an account with a calendar backend drops the server cache and resyncs it, the visibility kept
- GUI location: not required (diagnostics and maintenance)
- Validation: `tests/daemon_admin_slice.rs` (`mp_calendar_rebuild_matches_the_oracle`), `tests/daemon_calendar_slice.rs` (`calendar_list_shows_the_fake_calendars_and_the_invitation_calendars`, which syncs through it), `src/calendar_sync.rs` (`a_rebuild_keeps_the_hidden_calendars_hidden`), `src/store/calendar.rs` (`dropping_the_cache_keeps_the_visibility`), `src/calendar_cmd.rs` (`the_server_report_names_each_failed_calendar_or_the_error`), `tests/imip_integration.rs`
- Status: routed (P4-U14); the server resync since PERSO-200
- Note: attendee status is derived from the `invite.ics` payloads wherever it is displayed, so the iMIP half has no cached copy to rebuild; a Graph account without the calendar scope reports the re-login prompt as its resync's error.

### CAL-05 Invitation rendering with derived attendee statuses

- Classification: GUI parity
- Source anchor: `src/invite.rs`, `mp event show` (`src/calendar_cmd.rs`), the TUI's event card and invitation card
- Daemon surface: `calendar.view`, `event.get` and `message.invite` carry the derived statuses; `message.ics` hands out the raw payload an iMIP reply is built from
- GUI location: clients/desktop: an event carries one badge in the TUI's order (cancelled, organizer, else the user's answer, none on an event that invites nobody), and the shared event card shows When in the viewer's zone, Repeats, Where, Calendar, Organizer, "Your response", the description and every attendee with their status, in the Calendar view and as the reader's invitation card from `invite_get` (M4, #0131, PERSO-200; shell.md, "Calendar", "The card", reader.md, "Invitations")
- Validation: `tests/imip_integration.rs`, unit tests in `src/invite.rs`, `src/tui_tests/invites.rs`, `src/tui_tests/calendar.rs` (`golden_calendar_event_card`); `clients/desktop/src/app/calendar.test.ts` (`badges cancelled first, then organizer, then the user's answer, and an event that invites nobody none`), `clients/desktop/src/components/calendar/calendar.test.tsx` (`j and k move the cursor and the card follows; the occurrence of a series says so`), `clients/desktop/src/components/reader/invite.test.tsx` (`shows the event under the header with three enabled replies, and Accept sends and settles`), `clients/desktop/src-tauri/src/calendar.rs` (`invite_get_on_answers_the_card_of_an_invitation_and_null_for_a_plain_email`), `clients/desktop/src-tauri/src/fixture.rs` (`message_invite_answers_the_agenda_event_and_the_version_an_email_carried`)
- Status: routed (P5-U10) - the fold crosses the socket; GUI shipped (M4, #0131); the server events' attendees since PERSO-200

### CAL-06 Calendar changes reflected in every view without a refresh

- Classification: GUI parity
- Source anchor: implicit workflow driven by the daemon's calendar sync after each mail tick (`poll_account` in `src/calendar_sync.rs`) and by newly synced iMIP messages
- Daemon surface: `calendar.changed`, which a sync publishes only when the cached events moved, and an answer or a visibility change publishes too; `state.event` for the invitation mails
- GUI location: clients/desktop: the events and the calendars go stale on any account's `calendar.changed`, on a `state.invalidate` or `state.remove` of its mail, on its `sync.completed` and on every bootstrap, and are read again while the view shows, so a server change, an update or a cancellation reaches the view and an open invitation card without an `r` (M4, #0131, PERSO-200; shell.md, "Calendar", "Staleness")
- Validation: `tests/daemon_calendar_slice.rs` (`a_tick_syncs_the_calendar_and_announces_it`), `src/calendar_sync.rs` (`a_second_sync_brings_the_additions_changes_and_deletions`, `a_sync_that_reads_back_the_cache_changes_nothing`), `src/tui_tests/calendar.rs` (`a_calendar_changed_event_reloads_the_view`), `tests/imip_integration.rs`; `clients/desktop/src/components/calendar/calendar.test.tsx` (`reads again on calendar.changed, and only while it shows`, `follows an invitation's cancellation without a manual refresh`), `clients/desktop/src/components/reader/invite.test.tsx` (`follows invite_cancel: the card says cancelled and the replies are disabled with the TUI's sentence`, `follows invite_update: the card shows the new time`), `clients/desktop/src/app/calendar.test.ts` (`goes stale on calendar.changed, on any account's mail, and on a bootstrap`), `clients/desktop/src/app/rsvp.test.ts` (`calendar.changed reads the view again, and the cards of its own account only`), `clients/desktop/src-tauri/src/fixture.rs` (`invite_update_moves_the_start_and_raises_the_sequence`, `invite_cancel_flips_the_agenda_row_and_delivers_the_cancellation`)
- Status: shipped in the TUI and the desktop (PERSO-200); the desktop's invitation half since M4 (#0131), against the fixture's `invite_update` and `invite_cancel`
- Note: the CLI reads once per command and needs no event.

### CAL-07 List the calendars

- Classification: GUI parity
- Source anchor: `mp calendar list [-A NAME] [--json]` (`routed_calendar_list` in `src/main.rs`, `src/calendar_cmd.rs`), TUI `c` in the calendar view (the calendars overlay)
- Daemon surface: `calendar.list {account?}`: every calendar of the account's last sync in the server's order, with its backend, its `features` (PERSO-255; `write`, `propose-time`, `free-busy` and `server-reminders` on a Graph calendar, and `online-meeting` on one whose `allowedOnlineMeetingProviders` names Teams), visibility, colour and default flag, and the `imip` calendar of an account holding invitation mails
- GUI location: clients/desktop: `c`, the palette's "Show or hide calendars" and the header's Calendars open the calendars panel (a region named "Calendars"), every account's calendars from `calendar_list` with their colour and "(default)" on the account's default (M4, #0131, PERSO-200; shell.md, "Calendar", "Calendars")
- Validation: `tests/cli_calendar.rs` (`calendar_list_view_hide_and_show_through_the_cli`), `tests/daemon_calendar_slice.rs` (`calendar_list_shows_the_fake_calendars_and_the_invitation_calendars`), `src/calendar_cmd.rs` (`the_calendar_list_aligns_its_columns`), `src/store/calendar.rs` (`calendars_keep_the_server_order_and_their_visibility`), `src/tui_tests/calendar.rs` (`golden_calendar_calendars_overlay`); `clients/desktop/src/app/calendar.test.ts` (`c opens the calendars panel and reads them again`), `clients/desktop/src-tauri/src/fixture.rs` (`the_server_calendar_lists_views_a_range_and_hides_a_calendar`)
- Status: shipped in the CLI, the TUI and the desktop (PERSO-200)

### CAL-08 Show or hide a calendar

- Classification: GUI parity
- Source anchor: `mp calendar show|hide <calendar> [-A NAME]` (`src/main.rs`), TUI `Space` or `Enter` on a calendar in the calendars overlay (`toggle_calendar_visibility` in `clients/tui/src/app/calendar.rs`)
- Daemon surface: `calendar.set_visibility {account, calendar, visible}`, a local preference in `calendar_prefs` that a cache drop leaves alone and a store rebuild carries over, then `calendar.changed`; `calendar.view` filters on it unless `hidden` is asked for
- GUI location: clients/desktop: a checkbox in the calendars panel, named "<account>/<calendar>", calls `calendar_set_visibility` and says "Showing <account>/<calendar>" or "Hiding <account>/<calendar>"; the `calendar.changed` that follows reads the events and the calendars again (M4, #0131, PERSO-200; shell.md, "Calendar", "Calendars")
- Validation: `tests/cli_calendar.rs` (`calendar_list_view_hide_and_show_through_the_cli`), `tests/daemon_calendar_slice.rs` (`calendar_view_merges_dedups_and_hides`), `src/store/calendar.rs` (`a_range_query_is_half_open_and_honours_visibility_and_accounts`, `dropping_the_cache_keeps_the_visibility`), `src/tui_tests/calendar.rs` (`hiding_a_calendar_in_the_overlay_removes_its_events`); `clients/desktop/src/components/calendar/calendar.test.tsx` (`hiding a calendar takes its events out, and showing it brings them back`), `clients/desktop/src-tauri/src/calendar.rs` (`calendar_view_on_decodes_the_fixture_week_and_follows_a_hidden_calendar`)
- Status: shipped in the CLI, the TUI and the desktop (PERSO-200)
- Note: hiding a calendar never brings back the invitation mail its server event replaced, and the `imip` calendar hides like any other; `mp calendar view --hidden` shows the hidden calendars' events anyway.

### CAL-09 Show one event

- Classification: GUI parity
- Source anchor: `mp event show <event> [-A NAME] [--json]` (`src/main.rs`, `src/calendar_cmd.rs`), TUI `Enter` in the calendar view (the event card overlay, `CalendarOpenCard`)
- Daemon surface: `event.get {account, event}` on a server id or `imip:<row_id>`, with `series` `{master_id, summary?, recurrence?}` on an occurrence; the TUI's and the desktop's cards read the event `calendar.view` answered, and call no `event.get`
- GUI location: clients/desktop: the event card beside the days, or under them in the narrow layout, always shows the cursor event, and Enter or a double-click takes the focus to it; "Join the meeting" opens the online meeting link through `open_external` (M4, #0131, PERSO-200; shell.md, "Calendar", "The card")
- Card fields (PERSO-255): every client's card shows the series rule in words with "this occurrence changed" on an exception, the online meeting's service ("Teams meeting"), each attendee's proposed time under them, "new times not accepted" when the organizer refuses proposals, and "(no answer requested)" beside the user's response; `mp event show --json` carries `kind`, `is_online_meeting`, `online_meeting_provider`, `allow_new_time_proposals`, `response_requested`, `transaction_id`, `proposed_time` and `series`
- Validation: `tests/cli_calendar.rs` (`event_show_and_respond_through_the_cli`), `tests/daemon_calendar_slice.rs` (`a_series_invitation_gives_way_to_the_servers_occurrences`, which reads the series through `event.get`), `src/calendar_cmd.rs` (`the_event_card_reads_the_times_in_the_viewers_zone`, `the_event_card_shows_the_series_the_meeting_and_the_proposals`), `crates/mp-client/src/format.rs` (`the_series_line_names_the_rule_and_a_changed_occurrence`, `the_online_line_names_the_service_and_the_link`), `src/calendar_view.rs` (`an_imip_id_names_its_row`), `src/calendar_backend/graph/tests.rs` (`a_dumped_teams_meeting_reads_its_meeting_flags_and_a_proposal`, `a_dumped_weekly_rule_drops_the_fields_its_pattern_does_not_name`), `src/tui_tests/calendar.rs` (`golden_calendar_event_card`, `golden_calendar_agenda_two_line_rows`); `clients/desktop/src/components/calendar/calendar.test.tsx` (`lists every account's events from calendar_view by day, all-day first, each with its account and calendar`, `j and k move the cursor and the card follows; the occurrence of a series says so`)
- Status: shipped in the CLI, the TUI and the desktop (PERSO-200, card fields PERSO-255)

### CAL-10 Answer an event of the calendar

- Classification: GUI parity
- Source anchor: `mp event respond <event> accept|tentative|decline [-A NAME] [--comment TEXT] [--no-send-response] [--propose WHEN [--propose-end WHEN | --propose-duration D] [--zone ZONE]] [--json]` (`src/main.rs`), TUI `V` in the calendar view and on the event card (the respond overlay: Accept, Tentative, Decline, a comment, on a tentative or a decline the Propose and Until rows of a new time, and a send-response toggle)
- Daemon surface: `event.respond {account, event, response, comment?, send_response?, proposed_time?}` as an `operation.*`: a server event through the account's backend (Graph's `accept`, `tentativelyAccept` and `decline`, a proposal as `proposedNewTime`) and an at-once sync of its calendar, an invitation mail's event (`imip:<row_id>`) by the iMIP reply; a Graph account without the calendar scope is refused with the re-login prompt before the server is reached, and a proposal with an accept, without the response sent, on an invitation mail's event, on the user's own, a cancelled or an uncached event, or on one whose organizer takes no proposals is refused before an operation starts (PERSO-255), and so is a comment without the response sent, on every backend, since Graph refuses the pair with HTTP 400
- GUI location: clients/desktop: `V`, the palette's "Respond (accept / tentative / decline, comment)" and the card's Respond open the respond choice, a dialog named "RSVP" with the "Response" listbox, a Comment field, on a tentative or a decline of a server event whose organizer takes proposals "Propose a new time (optional)" with a Proposed start and a Proposed end (the event's length when empty), and on a server event "Send a response to the organizer", a proposal or a comment with the response off refused in the dialog; the card's Respond is disabled with the refusal under it for a cancelled event, the user's own and one that invites nobody; an answer is one `event_respond`, awaited as `rsvp`, and one the organizer was not told of settles as a failure in the TUI's words, "RSVP failed: ..., but the organizer could not be told", except a reply that waits in the outbox, and one a CalDAV server that does not schedule holds the answer of, which name the organizer under the answer as a create names an attendee, the CLI exiting 0 (M4, #0131, PERSO-200, PERSO-255, PERSO-348; shell.md, "Calendar", "Respond")
- Validation: `tests/cli_calendar.rs` (`event_show_and_respond_through_the_cli`, `a_new_time_is_proposed_and_taken_through_the_cli`, `a_deferred_reply_waits_in_the_outbox_and_exits_zero`, `a_refused_reply_on_a_server_that_does_not_schedule_keeps_the_answer`), `clients/tui/src/commands.rs` (`an_rsvp_line_says_a_reply_that_waits_or_did_not_reach`), `tests/daemon_calendar_slice.rs` (`an_answer_whose_reply_waits_or_is_refused_says_so`, `event_respond_records_every_answer_on_the_fake`, `event_respond_without_the_scope_is_the_relogin_prompt`, `event_respond_on_an_invitation_mail_sends_the_imip_reply`, `event_respond_proposes_a_new_time_with_a_tentative_or_a_decline`, `a_proposed_time_is_refused_before_any_server_call`), `src/calendar_backend/graph/tests.rs` (`a_proposal_rides_on_the_answer_as_its_proposed_new_time`), `crates/mp-core/src/calendar_write.rs` (`a_proposal_reads_its_time_against_the_event`), `src/tui_tests/calendar.rs` (`golden_calendar_respond_overlay`, `golden_calendar_respond_overlay_proposing`, `v_offers_a_proposed_time_where_the_organizer_and_the_calendar_take_one`, `an_answer_is_one_event_respond_with_its_comment_and_choice`), `clients/tui/src/app/keys.rs` (`the_respond_overlay_takes_an_answer_a_comment_and_the_toggle`, `the_respond_overlay_proposes_a_new_time_on_a_tentative_or_a_decline`); `clients/desktop/src/components/calendar/calendar.test.tsx` (`sends one event.respond with the comment and send_response on a server event, and no comment untold`, `an invitation mail's event offers no send-response choice and sends the daemon's default`, `a tentative or a decline proposes a new time with the window's zone; Accept and a silent answer send none`, `an invitation mail's event offers no proposed time, and the daemon refuses one by mail`, `refuses the organizer's event with the TUI's sentence, and the daemon's refusal reaches the notice line`), `clients/desktop/src/app/rsvp.test.ts` (`reads a calendar event in the TUI's order: cancelled, organizer, a server event that invites nobody`, `settles with the TUI-style line: an unsent answer says so, and a reply the organizer was not told of is a failure`, `says an answer whose reply waits, is parked or was refused as a create says it, failing only one that nothing else holds`), `clients/desktop/src-tauri/src/calendar.rs` (`an_answer_word_the_daemon_does_not_take_is_refused_before_any_call`), `clients/desktop/src-tauri/src/fixture.rs` (`event_respond_refuses_a_silent_imip_answer_then_settles_with_the_answer`, `event_respond_proposes_a_new_time_and_refuses_what_the_daemon_refuses`)
- Status: shipped in the CLI, the TUI and the desktop (PERSO-200); proposing a new time since PERSO-255
- Note: `--no-send-response` applies to a server event only, since an iMIP reply is the answer itself, and takes no `--comment`, which the daemon refuses and the TUI and the desktop hold back on their error line; `CAL-01` is the same method reached from the invitation mail. Exchange mails the organizer the proposal as an iCalendar `COUNTER` with the comment, and a decline with a proposal still takes the meeting off the attendee's calendar. The respond choice opened from an invitation mail offers the proposed time on any server event, since the mail's card does not carry the organizer's flag, and the daemon refuses a proposal the organizer does not take.

### CAL-11 Create an event

- Classification: GUI parity
- Source anchor: `mp event create [-A NAME] [--calendar ID] --summary TEXT --start WHEN [--end WHEN | --duration D] [--all-day] [--zone ZONE] [--location TEXT] [--body TEXT | --body-file PATH] [--to ADDR]... [--optional ADDR]... [--room ADDR]... [--teams] [--reminder MIN | --no-reminder] [--show-as WORD] [--transaction-id ID] [--repeat daily|weekly|monthly|yearly [--every N] [--on MO,WE] [--monthly-by date|weekday] [--until DATE | --count N]] [--json]` (`routed_event_create` in `src/main.rs`), TUI `n` in the calendar view (the event form overlay, `clients/tui/src/app/event_form.rs`: calendar, title, all day, date, start, end, location, attendees, optional, rooms, Teams, reminder, show as, repeats with every, on and ends, and the description in `$EDITOR`)
- Daemon surface: `event.create {account, calendar?, transaction_id?, event}` as an `operation.*`, answering `{operation_id, transaction_id}` at once: the times in `send.invite`'s forms read in the event's zone, the account's default calendar when none is named, a cached event with the transaction id settling without a server call when it matches the input and patched to match it when the retry changed it, else Graph's create with the transaction id, the answer written into the cache before the at-once sync; an account without a backend, an event typed wrong, a calendar that takes none, a Teams meeting on a calendar that offers no Teams and a sign-in without the calendar scope are refused before an operation starts; a `recurrence` makes a series, the pattern filled from the first day, Graph's `patternedRecurrence` with its `recurrenceTimeZone`, settling with the master whose occurrences the at-once sync brings
- GUI location: clients/desktop: `n`, the palette's "New event (the event form, on the cursor's day)" and the Calendar header's New event open a dialog named "New event" over the writable calendars (Calendar, Title, All day, Start, End, Location, Attendees, Optional, Rooms, Teams meeting, Reminder with None, Show as, Repeats with Every, On and Ends and the rule in words, Description); it creates through `event_create`, awaited as `event_create`, and a refusal stays on the form, while a failed create or one a daemon restart dropped opens it again as "New event (retry)" with Retry, which sends the same transaction id (PERSO-255; shell.md, "Calendar", "New event")
- Validation: `tests/cli_calendar.rs` (`event_create_through_the_cli`, `a_series_through_the_cli`), `tests/daemon_calendar_slice.rs` (`event_create_writes_through_and_a_retry_creates_nothing`, `event_create_retried_with_changes_patches_the_event_it_made`, `event_create_takes_an_all_day_range_and_a_calendar`, `event_create_refuses_before_an_operation_starts`, `event_create_without_the_scope_is_the_relogin_prompt`, `a_recurring_create_makes_a_series_the_sync_fills`), `src/calendar_backend/graph/tests/write.rs` (`a_changed_replay_of_a_transaction_patches_the_event_it_made`, `a_replay_patch_clears_what_the_replay_left_out`, `times_go_out_in_their_windows_zone_or_in_utc`, `a_recurring_create_posts_each_pattern`), `src/calendar_backend/fake.rs` (`a_changed_replay_of_a_transaction_patches_its_event`, `a_recurring_create_makes_a_series_and_its_occurrences`), `crates/mp-core/src/calendar_write.rs` (`a_timed_input_is_read_in_its_zone`, `a_bare_date_is_an_all_day_input`, `an_input_checks_its_words_and_addresses`, `an_input_as_a_patch_makes_the_event_match_it`, `an_input_matches_the_event_it_made_until_a_field_changes`, `a_rule_fills_its_pattern_from_the_first_day`, `a_rule_refuses_what_it_cannot_hold`), `src/tui_tests/calendar.rs` (`golden_calendar_event_form`, `the_event_form_creates_through_event_create_and_retries_with_its_transaction_id`, `golden_calendar_series_forms`), `clients/tui/src/app/event_form.rs` (`a_new_event_repeats_by_the_pattern_it_names`); `clients/desktop/src/components/calendar/event-form.test.tsx`, `clients/desktop/src/components/calendar/event-change.test.tsx` (`the form makes a weekly series whose occurrences join the calendar, and D on one cancels the whole series`), `clients/desktop/src/app/recurrence.test.ts`, `clients/desktop/src-tauri/src/calendar.rs` (`event_create_starts_the_operation_and_answers_its_transaction_id`, `a_series_is_read_and_changed_in_its_scope`)
- Status: shipped in the CLI, the TUI and the desktop (PERSO-255, single events and simple series)
- Note: a retry whose fields changed patches the event the first try made so it matches the retry, a field the retry left out cleared, whether the daemon finds that event in its cache or Graph's `ErrorDuplicateTransactionId` names it; an identical retry of a cached event settles without a server call; an all-day event's midnights go to Graph in the Windows name of the event's zone, so it covers that zone's days exactly. The TUI form and the desktop dialog offer the Teams toggle only on a calendar whose `features` carry `online-meeting`, which a mailbox without a Teams licence (EVOQS) lacks. The desktop keeps "New invitation" for an account without a calendar backend, whose invitation goes out by mail through `send.invite`.

### CAL-12 Update an event

- Classification: GUI parity
- Source anchor: `mp event update EVENT [-A NAME] [--scope occurrence|series] [--summary TEXT] [--start WHEN] [--end WHEN | --duration D] [--all-day] [--zone ZONE] [--location TEXT | --clear-location] [--body TEXT | --body-file PATH | --clear-body] [--to ADDR]... [--optional ADDR]... [--room ADDR]... [--clear-attendees] [--teams] [--reminder MIN | --no-reminder] [--show-as WORD] [--repeat ...] [--use-proposal ADDR] [--json]` (`routed_event_update` in `src/main.rs`), TUI `E` in the calendar view and on the event card (the event form overlay filled with the event's values, `EventForm::edit` in `clients/tui/src/app/event_form.rs`; on an occurrence a chooser first, `o` this occurrence or `s` the whole series, `EventForm::edit_occurrence` and `EventForm::edit_series`), and `p` on the organizer's card at a proposed time
- Daemon surface: `event.update {account, event, scope?, fields}` as an `operation.*`: the fields read against the cached event (`calendar_write::resolve_patch`, a new start keeping the length, the event's own zone), or in the `series` scope against the series master, Graph's `PATCH` with the fields named only on the occurrence's id or the master's, the answer written into the cache (an updated series into `calendar_series` with its calendar re-baselined) before the at-once sync; an invitation mail's event, an occurrence without a scope or a scope that does not fit, a new rule outside the series scope, a read-only calendar, an empty change, an attendee's change beyond reminder and show-as, a Teams link turned off or added on a calendar without Teams, a Teams meeting's description and a sign-in without the calendar scope are refused before an operation starts
- GUI location: clients/desktop: `E`, the palette's "Edit the event (the event form with its values)" and the event card's Edit open the event form as "Edit event" ("Edit event (your reminder and show-as)" for an attendee, every other field disabled) with the event's values; on an occurrence a dialog "Edit a recurring event" asks first, This occurrence (`o`) or The whole series (`s`), the series read through `event_get` into "Edit the whole series" with its Repeats section; Save changes sends `event_update` with the fields that changed, awaited as `event_change`, and a refusal stays on the form, while a failed update or one a daemon restart dropped opens it again with what was typed, kept for Edit on the event while another dialog is open (PERSO-255; shell.md, "Calendar", "Edit, cancel and delete")
- Validation: `tests/cli_calendar.rs` (`event_update_cancel_and_delete_through_the_cli`, `a_series_through_the_cli`), `tests/daemon_calendar_slice.rs` (`event_update_patches_the_fields_it_names_and_writes_through`, `event_update_refuses_before_an_operation_starts`, `an_update_the_server_refuses_leaves_the_cache_as_it_was`, `event_changes_on_a_read_only_calendar_are_refused`, `event_changes_without_the_scope_are_the_relogin_prompt`, `a_scope_that_does_not_fit_is_refused`, `an_occurrence_and_the_series_change_in_their_scope`), `src/calendar_backend/graph/tests/write.rs` (`a_typed_update_patches_graph_with_the_fields_it_names`, `an_update_patches_only_the_fields_it_names`, `occurrence_and_series_patches_reach_their_own_ids`), `crates/mp-core/src/calendar_write.rs` (`a_patch_reads_a_new_time_against_the_current_one`, `only_the_reminder_and_show_as_are_a_copys_own`), `src/tui_tests/calendar.rs` (`golden_calendar_event_edit_and_remove`, `an_attendee_edits_the_reminder_through_event_update`, `golden_calendar_series_forms`, `an_occurrence_asks_its_scope_before_a_change`), `clients/tui/src/app/event_form.rs` (`an_edit_form_sends_only_what_changed`, `an_attendee_edits_only_the_reminder`, `an_edit_sends_the_show_as_it_changed`, `an_untitled_event_saves_without_a_title`, `a_series_form_sends_its_rule_only_when_it_changed`), `src/calendar_backend/fake.rs` (`series_writes_behave_as_graph`); `clients/desktop/src/components/calendar/event-change.test.tsx`, `clients/desktop/src-tauri/src/calendar.rs` (`changes_start_event_change_operations_and_refusals_are_the_daemons_sentences`, `a_series_is_read_and_changed_in_its_scope`)
- Taking a proposed time (PERSO-255): `mp event update EVENT --use-proposal ADDR` moves the meeting to the time the attendee ADDR proposed, which `mp event show` lists under them; TUI `p` on the organizer's event card opens the edit form at the marked proposal (`Tab` marks the next when several attendees proposed); desktop "Use this time" beside each proposal on the organizer's card opens the edit form at it; all three send it as `event.update` of `start` and `end`, which tells every attendee; on an occurrence of a series the three take the proposal for that occurrence alone (`scope` occurrence, with no chooser, since the attendee proposed for the one meeting) and on a series master for the series; the TUI and the desktop refuse an attendee and a read-only calendar with the edit form's reasons, and the CLI with the daemon's
- Proposal validation: `tests/cli_calendar.rs` (`a_new_time_is_proposed_and_taken_through_the_cli`), `src/calendar_cmd.rs` (`the_event_card_shows_the_series_the_meeting_and_the_proposals`), `src/tui_tests/calendar.rs` (`golden_calendar_event_card_with_proposals`, `p_on_the_card_opens_the_edit_form_at_the_proposed_time`); `clients/desktop/src/components/calendar/event-change.test.tsx` (`taking a proposed time (PERSO-255)`)
- An invitation mail the account organised (PERSO-204): `mp event update imip:<row_id>`, TUI `E` and the desktop's Edit on an `imip:` event whose `is_organizer` is set send `event.update` on it, which the daemon sends by iMIP: the sent copy's `invite.ics` read back (`invite::organized_row`), the same `UID` at a `SEQUENCE` above every version the account holds (`reconcile::next_sequence`), the new version to the attendees of the new list first and, unless every one refused it for good, a `METHOD:CANCEL` to the ones it drops (told at once even when the new version waits in the outbox, which the failure says), one `SEQUENCE` below, which the organizer's agenda reads as their uninvitation; the operation is judged on the new version alone, and each attendee a message did not reach yet comes back with the server's reason under `queued` (it waits in the outbox and goes out with a later sync), `parked` (the server gave no verdict, so the row waits for `mp outbox retry` or discard) or `refused` (refused for good), which the CLI prints per recipient, and the TUI's status line and the desktop's notice name in the same three words; the sent copy (`reconcile::is_sent_copy`, the agenda's `is_organizer` rule) is the only row that reaches it; mail carries the summary, the time, the location, the description and the attendees, and a reminder, a show-as, a Teams link, a rule, a repeating invitation, one someone else organised and a blank scope are refused before an operation starts (the TUI and the desktop refuse the repeating one and the foreign one before the form opens, and their forms show no reminder, show-as or Teams row on an invitation mail); an update or a cancellation is refused while an earlier change of the same `UID` is still in the outbox with no final verdict (`invite::unsettled_change`: pending, sent with its copy not filed, or parked with no verdict), naming the row and `mp outbox discard` or `mp outbox retry` (a discard files locally a version some attendee may hold, so the next change builds on it), which the CLI prints, the TUI's form or status line and the desktop's notice show as the daemon's sentence; `mp event create --uid --sequence` on an account without a server calendar stays the hand-made form of the same update
- iMIP validation: `crates/mp-core/src/invite/organized.rs` (`an_update_supersedes_the_attendees_copy`, `an_update_names_the_attendees_it_drops_and_refuses_what_mail_cannot_carry`, `an_uninvitation_is_a_marked_cancel`), `crates/mp-core/src/reconcile.rs` (`the_next_sequence_is_above_every_version_held`, `an_organizer_cancelling_some_attendees_uninvites_them`, `a_marked_uninvitation_of_every_attendee_keeps_the_organizers_meeting`), `tests/imip_integration.rs` (`an_update_the_organizer_sends_moves_the_attendees_event`, `only_an_invitation_the_account_organised_is_changed`), `tests/daemon_calendar_slice.rs` (`event_update_resends_an_invitation_the_account_organised`, `an_update_nobody_received_cancels_nobody`, `an_update_names_the_attendees_the_server_refused`, `a_change_waits_for_a_deferred_update_that_replaced_every_attendee`, `a_change_is_taken_again_once_the_parked_update_went_out`, `a_change_waits_for_the_copy_of_the_one_before_it`, `a_discarded_update_someone_may_hold_is_the_version_a_later_change_builds_on`, `a_discarded_update_whose_copy_was_not_filed_is_the_version_a_later_change_builds_on`, `a_discarded_update_nobody_can_hold_leaves_the_version_before_it`, `two_updates_at_once_send_one`, `an_update_deferred_for_one_and_refused_for_another_says_which_waits`, `a_deferred_cancellation_of_a_dropped_attendee_waits_in_the_outbox`, `a_settled_update_names_who_waits_in_the_outbox_apart_from_who_was_refused`, `a_settled_update_names_who_is_parked_in_the_outbox`, `a_settled_cancel_names_who_waits_in_the_outbox`), `tests/cli_calendar.rs` (`an_invitation_the_account_organised_changes_through_the_cli`, `an_invitation_update_names_the_attendees_the_server_refused`, `an_invitation_change_says_who_waits_in_the_outbox_and_who_was_refused`), `crates/mp-client/src/format.rs` (`a_change_names_each_attendee_it_did_not_reach_yet`), `src/tui_tests/calendar.rs` (`an_invitation_the_account_organised_takes_e_and_d`), `clients/tui/src/commands.rs` (`a_changed_line_names_who_was_told_and_who_was_refused`, `a_changed_line_names_who_waits_in_the_outbox`), `clients/tui/src/app/event_form.rs` (`an_invitation_mail_form_shows_only_what_mail_carries`); `clients/desktop/src/components/calendar/event-change.test.tsx` (`an invitation mail the account organised (PERSO-204)`, `a settled change of an invitation mail`), `clients/desktop/src-tauri/src/fixture.rs` (`an_invitation_change_names_who_waits_in_the_outbox_and_who_was_refused`)
- Status: shipped in the CLI, the TUI and the desktop (PERSO-255, single events, occurrences and series; PERSO-204, a single invitation mail the account organised)
- Note: the TUI and desktop forms send only the fields that differ from what the form opened with, so a change made in Outlook to another field survives; the calendar stays the event's and a Teams meeting stays one. Both forms have a Show as row (free, tentative, busy, out of office, working elsewhere), busy on a new event and sent only when changed, and an attendee changes it with the reminder; an event without a title saves its other fields, and only clearing a title it had is refused. An occurrence's form names its series and sends no rule; the series' form holds the master's values and its rule, which it sends only when it changed, a rule no pattern names kept as it is until a pattern replaces it; a new time or rule of the series resets the occurrences changed on their own, as Outlook does. "This and all following occurrences" is not offered (decision of 2026-11-03).

### CAL-13 Cancel or delete an event

- Classification: GUI parity
- Source anchor: `mp event cancel EVENT [-A NAME] [--scope occurrence|series] [--comment TEXT] [--json]` and `mp event delete EVENT [-A NAME] [--scope occurrence|series] [--json]` (`routed_event_cancel`, `routed_event_delete` in `src/main.rs`), TUI `D` in the calendar view and on the event card (a confirmation overlay: a cancel with a comment for the attendees, a delete that tells nobody, and for someone else's meeting a status line pointing at `V`; on an occurrence the scope chooser first; a refused, failed or dropped one opens the overlay again with its comment and the reason, kept for `D` on the event while another overlay is open)
- Daemon surface: `event.cancel {account, event, scope?, comment?}` and `event.delete {account, event, scope?}` as `operation.*`: Graph's `cancel` with the comment, which tells every attendee, and `DELETE`, which tells nobody, on the occurrence's id or in the `series` scope the master's, the event (a series with every occurrence) removed from the cache before the at-once sync, an event already gone counting as done, and so a retry of the same call once the cache dropped the event (`calendar_removed_events`), while an id the cache never held is refused; a cancel of an event the user does not organize or that invites nobody, a delete of a live meeting, an occurrence without a scope or a scope that does not fit, a read-only calendar and a sign-in without the calendar scope are refused before an operation starts
- GUI location: clients/desktop: `D`, the palette's "Cancel the meeting (tells the attendees) or delete the event" and the event card's Cancel meeting or Delete open a confirmation named "Cancel the meeting?" (with a Comment field, Enter cancels) or "Delete the event?" (`y` or Enter deletes, `n` keeps), on an occurrence after "Cancel or delete a recurring event" asked This occurrence or The whole series ("Cancel this occurrence?", "Delete the whole series?"), sending `event_cancel` or `event_delete` with the scope, awaited as `event_change`, and a failed or dropped one opens the confirmation again with its comment (kept for `D` on the event while another dialog is open); the card's button is disabled with the reason on someone else's meeting (PERSO-255; shell.md, "Calendar", "Edit, cancel and delete")
- Validation: `tests/cli_calendar.rs` (`event_update_cancel_and_delete_through_the_cli`), `tests/daemon_calendar_slice.rs` (`event_cancel_tells_the_attendees_and_removes_the_meeting`, `event_delete_removes_an_event_that_tells_nobody`, `a_cancel_or_delete_the_server_lost_already_counts_as_done`, `event_changes_on_a_read_only_calendar_are_refused`, `event_changes_without_the_scope_are_the_relogin_prompt`, `an_occurrence_or_the_series_is_cancelled_in_its_scope`, `an_occurrence_or_the_series_is_deleted_in_its_scope`), `src/calendar_backend/graph/tests/write.rs` (`cancel_and_delete_name_the_event_and_count_a_gone_one_as_done`), `src/store/calendar.rs` (`a_removed_event_leaves_its_accounts_cache_and_is_remembered`, `a_removed_series_takes_its_occurrences_and_a_series_is_found_by_transaction`, `a_delta_prunes_what_left_a_series_and_a_removed_master_takes_its_occurrences`), `src/calendar_sync.rs` (`a_deletion_made_in_outlook_leaves_no_ghost_occurrence`), `src/tui_tests/calendar.rs` (`golden_calendar_event_edit_and_remove`, `d_deletes_an_event_that_tells_nobody_and_refuses_a_live_meeting`, `a_cancel_sends_its_comment_through_event_cancel`, `a_failed_cancel_asks_again_with_its_comment`, `an_occurrence_asks_its_scope_before_a_change`), `clients/tui/src/events_resync_tests.rs` (`a_restart_asks_again_for_a_dropped_cancel_with_its_comment`); `clients/desktop/src/components/calendar/event-change.test.tsx`, `clients/desktop/src-tauri/src/calendar.rs` (`changes_start_event_change_operations_and_refusals_are_the_daemons_sentences`)
- An invitation mail the account organised (PERSO-204): `mp event cancel imip:<row_id>`, TUI `D` and the desktop's Cancel meeting on an `imip:` event whose `is_organizer` is set send `event.cancel` on it, which the daemon sends by iMIP as a `METHOD:CANCEL` with `STATUS:CANCELLED` to every attendee at the next `SEQUENCE`; the event stays on the agenda, cancelled, and a cancelled one says so rather than offering a delete; on an override of one occurrence (kind `exception`) the scope chooser asks first, `occurrence` naming its `RECURRENCE-ID` and `series` the whole series; `mp event cancel imip:<row_id> --occurrence WHEN` (`event.cancel`'s `occurrence`) cancels one occurrence of such a series, its `RECURRENCE-ID` written in the form of the series' `DTSTART` and refused unless the series expands to it (its rule, `RDATE`s and `EXDATE`s, less the occurrences cancelled already), naming the nearest occurrences; a blank `--occurrence` is refused, never read as the whole series; a cancellation is refused, as an update is, while an earlier change of the same `UID` is still in the outbox with no final verdict; one whose attendees are none but the account itself is cancelled without any mail, its copy only filed in Sent, and settles with `nobody_invited`, which `mp event cancel` prints as `no mail was sent: nobody else was invited` and the TUI's status line and the desktop's notice add to the settled change (PERSO-389)
- iMIP validation: `crates/mp-core/src/invite/organized.rs` (`a_cancel_tombstones_the_attendees_copy`, `a_cancel_of_an_invitation_to_nobody_else_names_no_attendee`, `an_occurrence_cancel_is_written_in_the_form_of_the_series_start`, `an_occurrence_is_refused_when_the_series_cannot_have_it`, `an_occurrence_is_one_the_series_expands_to`, `an_all_day_occurrence_is_one_of_the_series_days`, `an_all_day_series_names_its_occurrence_by_its_day`, `a_utc_series_names_its_occurrence_in_utc`, `a_utc_series_names_its_neighbours_where_the_user_is`), `tests/imip_integration.rs` (`a_cancel_the_organizer_sends_tombstones_the_attendees_event`, `an_occurrence_the_organizer_cancels_leaves_the_attendees_series_live`), `tests/daemon_calendar_slice.rs` (`event_cancel_tells_the_attendees_of_an_invitation_the_account_organised`, `a_cancel_waits_for_a_queued_update_that_adds_an_attendee`, `a_cancel_waits_for_a_queued_update_and_its_uninvitation`, `an_occurrence_cancel_waits_for_the_one_queued_before_it`, `event_cancel_of_an_invitation_only_to_its_organizer_sends_nothing`, `event_cancel_after_an_update_dropped_every_other_attendee_sends_nothing`, `a_solo_cancel_on_a_server_that_files_its_own_sent_copy_survives_a_rebuild`, `a_solo_cancel_on_an_account_that_never_files_in_sent_survives_a_rebuild`), `tests/outbox_integration.rs` (`a_version_sent_to_nobody_with_no_server_copy_outlives_drains_and_a_rebuild`), `tests/cli_calendar.rs` (`an_invitation_the_account_organised_changes_through_the_cli`, `an_invitation_to_nobody_else_is_cancelled_without_mail_through_the_cli`, `a_graph_account_cancels_no_invitation_by_mail`), `src/tui_tests/calendar.rs` (`an_invitation_the_account_organised_takes_e_and_d`), `clients/tui/src/commands.rs` (`a_changed_line_says_no_mail_went_to_an_invitation_to_nobody_else`); `clients/desktop/src/components/calendar/event-change.test.tsx` (`an invitation mail the account organised (PERSO-204)`, `says no mail was sent when nobody else was invited`)
- Gap: one occurrence of an invitation mail's series (`--occurrence`) is named from the CLI only; the TUI and the desktop cancel the whole series or an override they list, since neither expands an invitation mail's rule into occurrences to pick from
- Status: shipped in the CLI, the TUI and the desktop (PERSO-255, single events, occurrences and series; PERSO-204, an invitation mail the account organised, one occurrence of its series from the CLI only)
- Note: the key is `D` in both apps rather than the design's `X`, which the desktop app gives to dismissing the newest notice in every view. The button the user presses says whether people get mail: a cancel always tells the attendees, a delete never does. An occurrence or a series deleted in Outlook leaves the cache with the next sync, though Graph's delta names only a removed master: the store drops a removed master's occurrences, and a series the delta re-sends keeps only the occurrences that came.

### CAL-14 Free/busy of the attendees and rooms

- Classification: GUI parity
- Source anchor: `mp calendar freebusy [-A NAME] [--on DATE | --from DATE --to DATE] [--interval MIN] [--zone ZONE] [ADDRESS]... [--json]` (`routed_calendar_freebusy` in `src/main.rs`, the rows from `render_freebusy` in `src/calendar_cmd.rs`), TUI the availability rows of the event form (`n` and `E` in the calendar view, `clients/tui/src/app/availability.rs`): a timeline from 07:00 to 20:00 with a row per person (You first, then the attendees and the rooms, each by name) under a legend and hour labels on the gridlines, a glyph and a colour per status, the chosen time a band across the rows marked under them, on an edit form the slots the event holds now in its own colour marked as "this event", "no free/busy" for an address the server cannot read, and the last rows kept, dimmed, while the next query runs
- Daemon surface: `calendar.freebusy {account, addresses, start, end, zone?, interval_minutes?}` as a client-scoped `operation.*`, settling `{account, start, end, interval_minutes, schedules}` with the account's own schedule first and each address once; Graph's `getSchedule`; an account without a backend, a backend without `free-busy`, Graph's limits (61 calendar days, a day under Graph's 62 so a clock change cannot push a range over, and slots of 5 to 1440 minutes), more than 20 addresses and a sign-in without the calendar scope are refused before an operation starts
- GUI location: clients/desktop: the event form's Availability grid under Start and End, on New event and on Edit, on a calendar whose `features` carry `free-busy`: a row per person and room from 07:00 to 20:00, each 30-minute slot coloured by status, the chosen time outlined, on Edit the time the event holds now ringed with a "this event" legend, "no free/busy" for an outside address; it asks `calendar_freebusy`, which blocks on the settle, once the day and the addresses have stood still for 500 ms (PERSO-255; shell.md, "Calendar", "New event")
- Validation: `tests/daemon_freebusy_slice.rs` (`calendar_freebusy_answers_the_account_and_each_address`, `calendar_list_reports_free_busy`, `calendar_freebusy_refuses_before_an_operation_starts`, `calendar_freebusy_without_the_scope_is_the_relogin_prompt`), `tests/cli_freebusy.rs` (`calendar_freebusy_through_the_cli`), `src/calendar_backend/graph/tests/freebusy.rs` (`a_free_busy_query_posts_the_addresses_the_range_and_the_interval`, `the_answer_reads_one_schedule_per_address_an_outside_one_its_error`, `an_address_the_answer_leaves_out_has_no_free_busy`, `a_refused_query_is_the_scope_or_the_servers_sentence`), `src/calendar_backend/fake.rs` (`free_busy_answers_the_known_addresses_and_none_for_the_others`), `crates/mp-core/src/calendar_freebusy.rs` (`a_day_query_asks_the_account_first_and_each_address_once`, `the_servers_limits_are_refused_before_the_call`, `a_view_is_each_slots_heaviest_status`), `src/calendar_cmd.rs` (`the_free_busy_rows_read_in_the_viewers_zone`), `crates/mp-client/src/format.rs` (`a_view_reads_as_one_glyph_per_slot`), `src/tui_tests/availability.rs` (`golden_calendar_event_form_availability`, `the_form_asks_free_busy_once_its_query_stands_still`, `no_free_busy_asks_nothing_and_a_refusal_is_the_rows_sentence`, `a_short_terminal_keeps_the_problem_line_under_the_rows`, `a_short_terminal_shows_the_repeat_rows_the_cursor_reaches`, `the_edit_form_asks_free_busy_once_its_query_stands_still`, `golden_calendar_event_edit_form_availability`, `the_rows_read_the_days_slots_from_seven_to_eight`, `the_rows_stay_while_the_next_query_runs`); `clients/desktop/src/components/calendar/availability.test.tsx`, `clients/desktop/src/app/availability.test.ts`, `clients/desktop/src-tauri/src/calendar.rs` (`calendar_freebusy_blocks_on_the_settle_and_answers_the_schedules`)
- Status: shipped in the CLI, the TUI and the desktop (PERSO-255)
- Note: the forms ask about the day of the event's start, the edit form exactly as the create form; an all-day event shows its first day without a chosen time. An address outside the tenant answers "no free/busy" inside the result, which does not fail the query.

### CAL-15 Reminders: list, snooze and dismiss

- Classification: GUI parity
- Source anchor: `mp calendar reminders [-A NAME] [--json]`, `mp calendar reminder dismiss <event> [-A NAME]` and `mp calendar reminder snooze <event> [--minutes N] [-A NAME]` (`src/main.rs`), TUI `R` from any view (the reminders overlay: `s` snooze for five minutes, `d` dismiss, Enter open the event), the status line's reminder pill and the activity log entry of a reminder that fires
- Daemon surface: the daemon's reminder task fires `calendar.reminder` at each due minute; `calendar.reminders {accounts?}` lists the waiting ones, and `calendar.dismiss_reminder {account, event}` and `calendar.snooze_reminder {account, event, minutes}` are commands that publish `calendar.reminders_changed` and, on a backend serving `server-reminders`, reach Graph's `dismissReminder` and `snoozeReminder`
- GUI location: clients/desktop: the reminder banner above the panes, over every view, lists each waiting reminder with Snooze (five minutes) and Dismiss and opens the event in the Calendar view from its summary; `R` focuses the first reminder's Snooze, Tab walks on to Dismiss and the next reminder, and Enter or Space presses the focused button in every view (PERSO-255; rust-layer.md, "The reminders")
- Validation: `tests/daemon_reminder_slice.rs` (`a_reminder_fires_snoozes_and_dismisses`, `the_presenter_follows_the_clients_connected`, `hiding_and_showing_a_calendar_moves_the_list`, `the_refusals`), `tests/cli_reminders.rs` (`reminders_list_snooze_and_dismiss_through_the_cli`), `src/daemon/reminders.rs` (`a_reminder_fires_once_at_its_due_minute`, `snooze_and_dismiss_decide_the_next_firing`, `cancelled_and_declined_events_never_fire`, `the_pending_list_changes_both_ways`), `src/store/reminders.rs` (`rows_round_trip_and_survive_a_cache_drop`), `src/store/rebuild.rs` (`a_rebuild_carries_the_calendar_reminders`), `src/tui_tests/reminders.rs` (`golden_reminders_overlay`, `the_overlay_snoozes_dismisses_and_opens`), `crates/mp-client/src/format.rs` (`a_reminder_says_when_its_event_starts`); `clients/desktop/src/components/reminders/reminders.test.tsx` (`lists a reminder as it fires, and Snooze takes it off through the daemon`, `R focuses the first Snooze, and Enter and Space press the banner's buttons in the Mail view`, `R focuses the first Snooze, and Enter presses it over a full-pane view`, `reads the waiting reminders at the bootstrap, and Dismiss takes one off`, `opens the event in the Calendar view from the banner and from a notification click`), `clients/desktop/src/app/reminders.test.ts`, `clients/desktop/src-tauri/src/fixture.rs` (`a_simulated_reminder_is_listed_and_dismissed`)
- Status: shipped in the CLI, the TUI and the desktop (PERSO-255)
- Note: the TUI and the desktop snooze for five minutes; the CLI takes `--minutes`. A dismissal in Outlook turns the event's reminder off, which the next sync reads, so the reminder leaves every client's list too.

### CAL-16 Exchange Web Services calendar backend for on-premises Exchange

- Classification: GUI parity as a backend variant
- Source anchor: `src/calendar_backend/ews.rs` and `ews/` (`fetch.rs`, `http.rs`, `ntlm.rs`, `parse.rs`, `write.rs`, `freebusy.rs`) and the shared element tree `calendar_backend/xml.rs`, `[accounts.ews]` in `crates/mp-core/src/config.rs` (`EwsSettings`, `EwsLogin`)
- Daemon surface: the same `calendar.*` and `event.*` methods as `CAL-07` to `CAL-15`, over the backend `calendar_backend = "ews"` names
- GUI location: clients/desktop, the same surfaces over an EWS account, and the Settings card's "Exchange calendar" and "Room calendars" lines from `config.get`'s `ews`, as `mp config show` prints its `[ews]` block (`settings.test.tsx`, `an EWS calendar account shows its Exchange login and room calendars`; `tests/daemon_config.rs`, `config_get_carries_the_calendar_backend_and_the_ews_settings`)
- Validation: `src/calendar_backend/ews/tests.rs` (the seam and the fixtures), `ews/tests/parse.rs` (every answer reader on the spike's sanitised answers in `tests/fixtures/ews/`), `ews/tests/sync.rs` (the calendars and delegate calendars, the baseline, the incremental sync, an item switching between a single event and a series through the store, the invalid state, the cut view, a refused login stopping the pass), `ews/tests/write.rs` (every response, create, update, cancel, delete and reminder envelope asserted whole, the transaction-property retry, the refused zones and rules, and on the live answers of 2026-11-18 `a_cancel_names_the_meeting_with_its_current_change_key` and `a_reminder_action_names_the_item_with_its_change_key_and_needs_an_update`), `ews/tests/freebusy.rs` (`the_utc_zone_has_two_distinct_transitions_since_exchange_refuses_one_day`, `a_working_elsewhere_block_shows_in_the_view_the_server_left_free` on live answers), `ews/tests/invite.rs` (`a_mail_is_found_in_either_folder_of_the_two_messages` on a live answer), `ews/http/tests.rs` (the NTLM login against a scripted HTTP server: one connection for both legs, a refused login asked once, a refused EWS password holding the IMAP login of its user and the reverse through the real login gate, the gate's deadline rule after and before the type 3, a server closing after its challenge, one offering no NTLM, a dropped login, timeouts), `src/calendar_backend/ews/ntlm/tests.rs` (MS-NLMP 4.2.4 vectors and the spike's captured messages)
- Status: selectable with `calendar_backend = "ews"` and served through the same methods as Graph (PERSO-256); the NTLM login and one GetFolder of the calendar were checked against TUM's server on 2026-11-13, and on 2026-11-18 every read, every write kind, free/busy, the reminder actions, two room calendars, the invitation lookup and connection reuse ran once each against it from the CLI, five answers that differed becoming fixtures and fixes (a cancel and a reminder action need the item's change key, free/busy's UTC zone, the per-folder FindItem messages, the merged view's working elsewhere)
- Note: every write envelope is built from Microsoft's schema documentation; what the live run of 2026-11-18 did not reach is marked in the code (the monthly and yearly rules, an emptied field, an all-day create, a room as an attendee), and the read envelopes are the spike's.
  An online meeting is refused, since on-premises Exchange makes no Teams link, so its calendars will list every feature but `online-meeting`.

### CAL-17 CalDAV calendar backend

- Classification: GUI parity as a backend variant
- Source anchor: `src/calendar_backend/caldav.rs` and `caldav/` (`dav.rs`, `http.rs`, `ical.rs`, `event.rs`, `write.rs`) and the shared element tree `calendar_backend/xml.rs`, `[accounts.caldav]` in `crates/mp-core/src/config.rs` (`CaldavSettings`, `CaldavLogin`), the `UID` lookup of an invitation mail in `calendar_sync::invite_server_key`
- Daemon surface: the same `calendar.*` and `event.*` methods as `CAL-07` to `CAL-14`, over the backend `calendar_backend = "caldav"` names, its calendars listing `write` and `free-busy`, the latter only when the principal names a schedule outbox; `CAL-15`'s reminders fire from each event's first `VALARM` and are dismissed and snoozed in mp, since the calendar lists no `server-reminders`
- GUI location: clients/desktop, the same surfaces over a CalDAV account, and the Settings card's "CalDAV calendar" line from `config.get`'s `caldav`, as `mp config show` prints its `[caldav]` block (`settings.test.tsx`, `a CalDAV calendar account shows its CalDAV login, as an EWS card shows its Exchange login`; `tests/daemon_config.rs`, `config_get_carries_the_caldav_settings`; `src/config_cmd/show.rs`, `a_caldav_account_shows_its_login_or_what_its_table_lacks`)
- Validation: `src/calendar_backend/caldav/tests.rs` (against a server held in memory that answers discovery with Zimbra's answers in `tests/fixtures/caldav/`: discovery and the well-known fallback, the event calendars, the baseline, the unmoved ctag, the etag comparison, sync-collection where offered, the create its retry cannot duplicate, the updates over an etag, the cancels and deletes, the answer and its send choice, free/busy through the outbox, the `UID` lookup, a refused login held, a server that does not schedule: the account without SMTP refused, the REQUEST, CANCEL, uninvitation and REPLY each write owes, a mailed reply and an organizer's mailed change brought into the copy), `caldav/event.rs` (the client-side expansion of `RRULE`, `RDATE`, `EXDATE` and overrides, the reminder from `VALARM`), `caldav/write.rs` (every change to a resource, a series change reaching its overrides), `caldav/ical.rs`, `caldav/dav.rs`, `caldav/http/tests.rs` (Basic over a scripted server, a redirect followed on its host only, a 401 the gate then holds), `src/calendar_sync.rs` (`a_caldav_invitation_is_looked_up_by_its_uid`, `the_replies_that_came_by_mail_are_applied_once_where_the_server_leaves_them`, `the_organizers_mailed_changes_reach_the_attendees_copy_once`), `src/calendar_backend/mod.rs` (`the_choice_follows_the_setting`, `the_caldav_backend_takes_its_stored_password`), `tests/daemon_calendar_slice.rs` (`a_server_that_does_not_schedule_has_the_daemon_mail_what_its_writes_owe`, `a_refused_invitation_on_a_server_that_does_not_schedule_still_settles_the_create`, `an_invitation_newer_than_the_server_copy_wins_the_view`), `tests/cli_calendar.rs` (`event_create_names_whom_the_invitation_mail_did_not_reach`), `clients/tui/src/commands.rs` (`a_created_line_names_who_the_invitation_did_not_reach`), `clients/desktop/src/components/calendar/event-form.test.tsx` (`a settled create names who took the invitation ...`)
- Status: selectable with `calendar_backend = "caldav"` and served through the same methods as Graph and EWS (PERSO-257); on 2026-11-28 and 29 discovery, the listing, the sync, every write kind on a single event and on a series, free/busy and the `UID` query ran against OVH Zimbra from the CLI (`.agents/workflow/2026-11-12-calendar-and-open-tickets/live-checks-caldav-2026-11-28.md`)
- Note: on a server that advertises no `calendar-auto-schedule` mp sends the invitations, updates, cancellations and replies as iMIP mail from the account's SMTP and brings the replies and organizers' changes that come by mail into the calendar (PERSO-348; checked live against a local Radicale on 2026-11-29); an account without SMTP is refused a write that would tell somebody. Proposing a new time was not reachable live, and `propose-time` is not listed, since no server mp was checked against was seen to honour an iTIP `COUNTER`.

## Client-side integrations

### INT-01 Open `config.toml` in the editor

- Classification: GUI parity
- Source anchor: TUI `sc` (`clients/tui/src/app/keymap.rs:821`); CLI `mp config open` (`cmd_config_open` in `src/main.rs`, PERSO-320)
- Daemon surface: `config.get`'s `path` for the location; `config.reload` once the editor changed the file, and no call when it did not
- CLI location: `mp config open` runs the first of `$VISUAL` and `$EDITOR` naming a terminal editor, else the first one set (`mp_core::editor`), on the file `mp config path` prints, then prints the reload's line, or its refusal with the path and line and the line saying the old configuration stays, and each load warning (`tests/daemon_config.rs`, `config_open_*`); the TUI's `sc` runs the same editor and, on a changed file, the same `config.reload`, with the outcome on its status line and each warning in its activity log (`clients/tui/src/actions.rs`, `config_edit_tests`)
- GUI location: clients/desktop: `sc` from every view, the palette's "Open config.toml in $EDITOR", and "Open config.toml" in the Settings view and on the config.toml banner call `config_open`, which opens `config.get`'s `path` in the external editor and keeps the file's bytes; each return to the window then calls `config_reload_if_changed`, which runs `config.reload` once per saved edit and no call when the file did not change, since the app does not wait for the editor (PERSO-325), and the Settings view's Reload calls `config_reload` (M4, #0131; shell.md, "config.toml and the daemon log" and "Settings")
- Validation: `clients/desktop/src/components/activity/activity.test.tsx` (`s c and s f open them from Mail and from Contacts, and s l works there too`, `says why when there is no config.toml or no log yet, and logs it as a warning`), `clients/desktop/src/components/settings/settings.test.tsx` (`Open config.toml hands the daemon's file to the editor`, `coming back to the window after Open config.toml reloads each saved edit once, as Reload says it (PERSO-325)`, `Reload says what the swap did, logs it once, and reads the configuration again`), `clients/desktop/src-tauri/src/daemon_files.rs` (`config_open_on_journals_the_editor_on_the_daemons_path`, `config_open_on_an_absent_configuration_is_not_found_and_opens_nothing`, `config_open_on_an_invalid_configuration_still_opens_it`, `a_focus_after_config_open_finds_each_saved_edit_once`)
- Status: GUI shipped (M4, #0131)
- Note: the GUI equivalent is the settings surface plus an explicit reveal or open action.

### INT-02 Open the log file in the editor

- Classification: GUI parity
- Source anchor: TUI `sf` (`clients/tui/src/app/keymap.rs:830`), the `OpenLogFile` action (`clients/tui/src/app/types.rs:1597`)
- Daemon surface: `diagnostic.log_path`, which answers the dated file the daemon is writing (`<data_dir>/logs/mailypoppins-<date>.log`), the same file the TUI's `sf` opens
- GUI location: clients/desktop: `sf` from every view and the palette's "Open log file in $EDITOR" call `log_open`, which opens the file `diagnostic.log_path` names in the external editor (M4, #0131; shell.md, "config.toml and the daemon log")
- Validation: `tests/daemon_diagnostics.rs`; contract in ticket #0125 (P6-U7); `clients/desktop/src/components/activity/activity.test.tsx` (`s c and s f open them from Mail and from Contacts, and s l works there too`, `the palette's rows run them`), `clients/desktop/src-tauri/src/daemon_files.rs` (`log_open_on_journals_the_editor_on_the_dated_log`, `log_open_on_a_missing_log_is_not_found_and_opens_nothing`)
- Status: routed (P6-U8); GUI shipped (M4, #0131) as the open-in-editor action; the desktop shows the daemon's log only in the editor
- Note: the GUI provides a log view plus an explicit reveal or open-in-editor action; `mp daemon logs` is the same file paged over the socket.

### INT-03 Clipboard writes for selectors, paths, and addresses

- Classification: GUI parity
- Source anchor: the clipboard actions in `clients/tui/src/actions.rs`
- Daemon surface: client-side in every client
- GUI location: clients/desktop: every copy goes through `copyText` in `src/lib/clipboard.ts`, which calls `navigator.clipboard.writeText` from the key or click handler and says "Copied <what>" or "The clipboard refused <what>": `y` and the reader's Copy menu (sender address, `mp://` link, subject) with their palette rows, `c` on a contact, a refused link's Copy and the device-code dialog's "Copy code"; the clipboard-manager plugin is not installed (M4, #0131; shell.md, "Modules", reader.md, "The toolbar")
- Validation: `clients/desktop/src/lib/clipboard.test.ts` (`writes the text and says what it copied`, `calls the clipboard before it returns, while the key press still counts as a user action`, `says the clipboard refused it when the write is rejected`), `clients/desktop/src/components/activity/activity.test.tsx` (`the Copy menu copies the sender's address, the mp:// link and the subject`, `the palette's copy rows act on the open message, and say so without one`), `clients/desktop/src/components/contacts/contacts.test.tsx` (`c copies the address through the clipboard and arms no c family key`)
- Status: GUI shipped (M4, #0131) against the tests' clipboard stand-in; whether WKWebView takes the write from a key press has not been checked in a real window

### INT-04 Browser launch for HTML parts and OAuth verification URLs

- Classification: GUI parity
- Source anchor: the browser actions in `clients/tui/src/actions.rs`, `src/config_cmd/oauth2.rs`
- Daemon surface: client-side in every client
- GUI location: clients/desktop: a refused link's "Open in browser" in the reader footer calls `open_external` for http, https and mailto only (M1, #0129); `tb` and the toolbar's Open in browser hand the daemon's HTML rendition to the default browser (M3, #0131; reader.md, "The browser rendition"); the device-code dialog's "Open verification page" opens the provider's https URL through `open_external` (M4, #0131; shell.md, "The device-code dialog")
- Validation: `clients/desktop/src/components/reader/reader.test.tsx` (`shows a refused link in the reader footer and opens it only on the click, once`, `cannot hand a non-web scheme to the opener, and the notice dismisses`, `tb and the toolbar open the daemon's rendition in the browser, and a message without markup says so`), `clients/desktop/src/components/settings/wizard.test.tsx` (`a Microsoft 365 account signs its candidate in on the Connection step, tests it, and the write promotes the sign-in`)
- Status: GUI shipped (M1, #0129) for reader links, (M3, #0131) for HTML parts, and (M4, #0131) for the OAuth verification URL

### INT-05 Desktop notifications for new mail

- Classification: GUI parity
- Source anchor: `crates/mp-core/src/notify.rs`, using osascript on macOS and notify-send on Linux with sanitized payloads; a test build records into `notify::test_sink` instead and panics without a capture, so no test reaches the host's notification centre
- Daemon surface: `mail.arrived {account, arrivals, presenter, presenter_connection}` (PERSO-186), published by the account's arrival runner (`src/daemon/runtime/arrival_runner.rs`) once per tick that brought mail worth a notification, after the blocked senders and the hooks are done with it: unread, still in the Inbox, from neither a blocked sender nor the account's own address, and above what the account held before the tick, or before the tick that first failed to write it (PERSO-335) (`src/sync/engine.rs`, `src/graph.rs`, `src/daemon/arrivals.rs`); the presenter is elected as a reminder's is
- GUI location: clients/desktop: `src-tauri/src/new_mail.rs` raises the notification through `tauri-plugin-notification` with the TUI's text when the event names this app's connection; a click brings the window forward on that account's Inbox, asking first when an embedded editor runs (PERSO-305); the TUI's notification, sent through `osascript` or `notify-send`, opens nothing when clicked
- Validation: unit tests in `crates/mp-core/src/notify.rs`, `src/daemon/arrivals.rs` and `src/daemon/runtime/arrival_runner.rs`; `only_inbox_mail_above_the_previous_top_is_announced` (`src/sync/engine.rs`), `only_mail_newer_than_the_store_is_announced` (`src/graph.rs`); a late-written arrival (PERSO-335) by `an_arrival_written_on_a_later_pass_is_announced_once`, `an_arrival_that_fails_on_several_passes_keeps_its_first_answer`, `mail_that_was_no_arrival_when_it_first_failed_is_not_announced_late`, `a_failure_row_from_before_the_arrival_column_is_not_announced` and `a_failure_no_date_could_judge_holds_no_answer_and_is_not_announced` (`src/sync/engine.rs`), `an_arrival_the_store_would_not_write_is_announced_by_the_pass_that_writes_it` (`src/graph.rs`), `the_first_failures_answer_stands_and_is_handed_over_once` and `an_older_store_gains_the_arrival_column_and_keeps_its_failure_rows` (`src/ingest.rs`), `a_rebuild_drops_the_ingest_failures_with_the_cursors_and_the_messages` (`src/store/rebuild.rs`) and `an_arrival_the_server_refused_is_announced_once_it_is_sent` (`tests/daemon_sync_slice.rs`); `new_mail_notifies_only_as_the_presenter` and `a_tick_refreshes_the_list_and_leaves_new_mail_to_its_own_event` (`src/tui_tests/events.rs`); `clients/desktop/src-tauri/src/new_mail.rs` and `simulated_new_mail_is_announced_for_this_app_to_present` (`src-tauri/src/fixture.rs`); the click's `mail:open` in `reminders.test.tsx` ("a new-mail notification click") and `reducer.test.ts` (the two PERSO-305 cases)
- Status: shipped in the TUI and the desktop (PERSO-186); the CLI never notifies
- Note: the daemon decides which mail deserves a notification and which client presents it; a client only shows it. The TUI notifies only with `notifications = true`; the desktop app always does, as for reminders, and the system's notification settings silence it.

### INT-06 Editor suspension and resume around an external `$EDITOR`

- Classification: GUI parity
- Source anchor: `Action::suspends_terminal` (`clients/tui/src/app/types.rs:1716`) and the suspend path in `clients/tui/src/lib.rs`
- Daemon surface: client-side
- GUI location: clients/desktop: nothing is suspended; `editor_open` starts the resolved external editor and never waits for it to exit, and the editing banner names the draft and the editor until Done (M3, #0131; rust-layer.md, "Drafts and the editor", shell.md, "The editing banner")
- Validation: unit tests in `clients/tui/src/app/types.rs`; `clients/desktop/src-tauri/src/editor.rs` (`the_env_and_the_setting_win_over_visual_editor_and_the_probes`, `a_nonzero_exit_inside_the_window_is_a_setup_error`), `clients/desktop/src/components/compose/compose.test.tsx` (`names the draft and the editor; Reopen runs the editor again and Done ends the session`)
- Status: GUI shipped (M3, #0131) as the external-editor handoff for GUI editors, and (M5, #0130) as the embedded session for terminal editors
- Note: the GUI replaces suspension with the embedded PTY session.

### INT-07 System notifications for calendar reminders

- Classification: GUI parity
- Source anchor: `mp_core::notify::notify_reminder` (`crates/mp-core/src/notify.rs`), which the TUI calls on a `calendar.reminder` whose `presenter_connection` is its own connection when `notifications = true`; an elected TUI with `notifications = false` shows the status line only
- Daemon surface: `calendar.reminder`'s `presenter_connection` and `presenter`, the one connection the daemon elects among the bootstrapped ones and its kind: the most recently bootstrapped desktop app, else the most recently bootstrapped TUI, else none; each client learns its connection id from `state.bootstrap`'s `connection`, and only the client on the elected connection raises the notification, so a reminder notifies once however many clients are open
- GUI location: clients/desktop: `src-tauri/src/reminders.rs` raises the notification from Rust through `tauri-plugin-notification`, titled by the summary with when and where as its body and no action buttons; a click brings the window forward on the event, the reminders already waiting are notified once at launch, and the palette's "Show a test reminder notification" raises a made-up one (PERSO-255; rust-layer.md, "The reminders"; decision log, 2026-11-04)
- Validation: `tests/daemon_reminder_slice.rs` (`the_presenter_follows_the_clients_connected`, `a_reminder_fires_snoozes_and_dismisses`), `src/tui_tests/reminders.rs` (`a_fired_reminder_notifies_only_as_the_presenter`), `crates/mp-core/src/notify.rs` (`a_reminder_shows_its_summary_and_when`), `clients/desktop/src-tauri/src/reminders.rs` (`a_click_names_the_reminders_event`, `only_this_apps_connection_presents`, `the_test_notification_opens_no_event`), `clients/desktop/src-tauri/src/session.rs` (`the_observer_sees_each_applied_event_once`); whether macOS 26 shows the plugin's `NSUserNotificationCenter` notification is a live check
- Status: shipped in the TUI and the desktop (PERSO-255); the CLI never notifies

## Status, activity, logging, and help

### OBS-01 Activity log overlay with scrolling and a filter

- Classification: GUI parity
- Source anchor: TUI `!` (`clients/tui/src/app/keymap.rs:695`), `sl` (`clients/tui/src/app/keymap.rs:812`), `/` and `l` inside the overlay (ACTIVITY LOG keymap section; `l` cycles the lowest level listed, `ActivityLevelFilter` in `clients/tui/src/app/types.rs`, PERSO-218)
- Daemon surface: `state.event` activity stream; the overlay itself is client-side
- GUI location: clients/desktop: `sl`, the sidebar's Activity entry and the palette's "Activity log overlay" open the activity log dialog, the newest 100 lines this window reported (its notices, `sync.completed`, `config.changed`, `config.invalid` and the end of a hold) with their level, scrolled with `j`/`k`, `d`/`u`, `gg`/`G`, filtered with `/`, and cut to the lines at or above a level with `l` or the Level buttons (all, warnings and errors, errors; PERSO-218); `!` hides or shows the activity area's notices and never a live hold card, since the desktop has no bottom log pane (M4, #0131; shell.md, "Activity log")
- Validation: TUI golden frames; `clients/tui/src/ui/activity.rs` (`l_lists_only_the_lines_at_or_above_the_chosen_level`, `the_level_combines_with_the_filter_and_resets_on_close`); `clients/desktop/src/components/activity/activity.test.tsx` (`s l lists what the window reported, oldest first, with each level, and Escape closes it`, `filters on text and level: / goes to the field, Enter back to the lines, Escape clears, then closes`, `l and the Level buttons list only the lines at or above the level, which the pressed button names (PERSO-218)`, `opens at the end and scrolls with j/k, d/u, gg and G`, `hides the notices and never the live hold card, and shows them again`), `clients/desktop/src/app/activity.test.ts` (`keeps the newest ACTIVITY_LOG_CAP lines, oldest first, with rising ids`, `logs sync.completed at the daemon's severity, config.changed and config.invalid`, `keeps the lines at or above a level, before the text filter, and l cycles all, warnings, errors (PERSO-218)`)
- Status: GUI shipped (M4, #0131), the level filter in both clients (PERSO-218); the log holds only what this window heard since it started

### OBS-02 Command palette over every runnable action

- Classification: GUI parity
- Source anchor: TUI `:` (`clients/tui/src/app/keymap.rs:663`) and `Ctrl+p` (`clients/tui/src/app/keymap.rs:673`), `palette_actions()` (`clients/tui/src/app/keymap.rs:1812`)
- Daemon surface: client-side, derived from `KEYMAP` so it cannot drift from the bindings
- GUI location: clients/desktop: `:` or `Ctrl+p` opens the command palette over every row of the generated `keymap.json` and the desktop's own rows, each runnable or disabled with its badge (M1, #0129); a query matches each row's section, label and keys and lists the best match first, scored by cmdk's `command-score`, which the TUI's `command_score` ports
- Validation: unit tests in `clients/tui/src/app/keymap.rs`, `clients/tui/src/app/keys.rs` (`command_score_matches_cmdk`, `command_palette_ranks_the_best_match_first`), TUI golden frames; `clients/desktop/src/components/palette/palette.test.tsx` (`lists every action of the generated keymap`, `ranks the best match first across sections, so a typed name and Enter run it`, `marks what this build cannot run as disabled with its milestone`, `runs an enabled action`), `clients/desktop/src/keymap/keymap.test.tsx` (`: and Ctrl+p open the palette, ? the key help`)
- Status: GUI shipped (M1, #0129)

### OBS-03 Help overlay and hint bar

- Classification: GUI parity
- Source anchor: TUI `?` (`clients/tui/src/app/keymap.rs:706`), `help_sections()` (`clients/tui/src/app/keymap.rs:2119`)
- Daemon surface: client-side, generated from the same `KEYMAP`
- GUI location: clients/desktop: `?` opens the key help, the generated `keymap.json`'s sections followed by the desktop's own keys (M1, #0129)
- Validation: unit tests in `clients/tui/src/app/keymap.rs`, TUI golden frames; `clients/desktop/src/keymap/keymap.test.tsx` (`: and Ctrl+p open the palette, ? the key help`), `clients/desktop/src/components/palette/palette.test.tsx` (`the key help lists the desktop client's own keys after the TUI's`)
- Status: GUI shipped (M1, #0129) for the help overlay; the desktop has no hint bar

### OBS-04 Status line carrying counts, badges, operation progress, and persistent errors

- Classification: GUI parity
- Source anchor: `clients/tui/src/ui/status.rs`
- Daemon surface: `state.bootstrap` summaries, then `state.event` and `operation.*` progress
- GUI location: clients/desktop (M1, #0129)
- Validation: unit tests in `clients/tui/src/ui/status.rs`, TUI golden frames
- Status: not started

### OBS-05 Structured logging into the platform log directory

- Classification: diagnostics and maintenance
- Source anchor: `src/timing.rs`, the `OpenLogFile` action (`clients/tui/src/app/types.rs:1597`)
- Daemon surface: `diagnostic.log_path` and `diagnostic.logs`; the daemon writes its own log, the dated `<data_dir>/logs/mailypoppins-<date>.log` that `src/config.rs` installs and `src/timing.rs` writes its `[TIMING]` lines into
- GUI location: not required (diagnostics and maintenance)
- Validation: unit tests in `src/timing.rs`; the wire surface in `tests/daemon_diagnostics.rs`, contract in ticket #0125 (P6-U7)
- Status: routed (P6-U8)
- Note: `<data_dir>/logs/daemon.log` is a different file, the stdio of a detached `mp daemon start`, and is empty for a daemon started in the foreground.

### OBS-06 Dump the key bindings as Markdown or JSON

- Classification: CLI automation
- Source anchor: `mp util dump-keys [--json]`, `clients/tui/src/app/keymap.rs`, `scripts/regen-website-keys.sh` feeding `website/src/data/tui-keys.json`
- Daemon surface: none; it needs no daemon
- GUI location: not required (CLI automation)
- Validation: `docs/baselines/pre-daemon/tui-keys.json`, byte-identical to the website copy
- Status: not started
- Note: the data feed the GUI key help reuses rather than duplicating (`ANO-8`), and the artifact that goes stale against a newer `keymap.rs` unless it is regenerated after `cargo install --path .` (`ANO-1`).

### OBS-07 Theme configuration

- Classification: GUI parity
- Source anchor: the top-level `theme` key in `config.toml` (`src/config.rs:25`), `clients/tui/src/theme.rs`, ticket #0023
- Daemon surface: client-side; each client reads its own theme at startup and switches it from its own palette
- GUI location: clients/desktop: Settings' Theme buttons (Dark, Light, System) and the palette's "Theme: dark", "Theme: light" and "Theme: system", stored as the `theme` key of `desktop.json` through `setting_get|set`, dark by default, with system following `prefers-color-scheme`; the light palette is `:root.light` in `src/index.css` (#0136; shell.md, "Theme"; design-tokens.md)
- Validation: `test_parse_config_with_theme` (`src/config.rs:1602`); the TUI's switch (PERSO-440): `clients/tui/src/theme_key.rs` (`a_present_theme_changes_only_its_value`, `an_absent_theme_is_a_line_after_the_last_root_value`, `a_save_replaces_the_file_whole_through_a_symlink_and_keeps_its_mode`, `a_save_waits_for_the_lock_and_gives_up_after_its_budget`), `tests/daemon_config.rs` (`config_add_account_waits_for_the_config_lock_and_keeps_a_write_made_meanwhile`, `config_init_replace_waits_for_the_config_lock`), `clients/tui/src/app/keys.rs` (`command_palette_lists_every_theme_and_marks_the_current_one`, `command_palette_switches_the_theme`), `clients/tui/src/app/theme_switch_tests.rs`, `clients/tui/tests/theme_switch.rs`, `clients/tui/src/ui/golden_frames.rs` (`a_theme_switch_leaves_no_colour_of_the_old_theme`, `a_theme_switch_keeps_the_terminal_depth`, `golden_command_palette_themes`); `clients/desktop/src/app/theme.test.tsx` (`puts the light or dark class, color-scheme and its meta on the document`, `system paints the system's scheme and follows its changes until another theme is applied`, `the stored theme is painted at startup and kept in the store`, `Settings' Theme buttons paint at once and store the choice`, `the palette has Theme: dark, light and system, with no key`), `clients/desktop/src/design/contrast.test.ts` (`keeps every pair at or above its minimum`, per palette)
- Status: GUI shipped (after M4, #0136)
- Note: the TUI reads config.toml's `theme` at startup, and its command palette's `Theme: <name>` rows switch it at once and save it to that key (PERSO-440), so a hand edit alone shows at restart; the desktop does not read that key, and a theme chosen in its Settings or palette paints at once. The two palettes list different themes (the TUI its seven built-ins, the desktop dark, light and system), which is the existing per-client split of this row, not a gap.
- Note: every TUI theme draws its panes as cards on a canvas the TUI paints in the theme's background (`clients/tui/src/ui/mod.rs`, `paint_canvas`), which under `terminal` is the terminal's own; the TUI brings its colours down to 256 or to none under `NO_COLOR` (`theme::Depth`), and the desktop has no counterpart to either, since its window has its own chrome.

### OBS-08 Quit the client while leaving durable work in place

- Classification: GUI parity
- Source anchor: TUI `q` (`clients/tui/src/app/keymap.rs:620`)
- Daemon surface: client disconnect; the daemon keeps running
- GUI location: clients/desktop (M1, #0129)
- Validation: TUI golden frames
- Status: not started
- Note: in the GUI, closing the window exits the client and leaves the daemon running.

## Daemon administration and lifecycle

Every capability in this group is new in this plan and had no pre-daemon source anchor, so this layer is greenfield and carries no legacy compatibility burden (`ANO-10`).
The source anchors below are the entry points the plan created; the daemon, the socket and the lifecycle commands are all in the tree now.

### LIF-01 Run the daemon in the foreground

- Classification: daemon administration
- Source anchor: none, new in this plan; entry point `mp daemon run`
- Daemon surface: the process itself, binding `<data_dir>/runtime/daemon.sock`
- GUI location: not required (daemon administration)
- Validation: `tests/daemon_lifecycle.rs`, `tests/daemon_runtime_paths.rs`
- Status: shipped (P2-U7, ticket #0120)

### LIF-02 Start a detached daemon and wait for readiness

- Classification: daemon administration
- Source anchor: none, new in this plan; entry point `mp daemon start`
- Daemon surface: `daemon.start.lock` for startup exclusion, then a handshake on the socket
- GUI location: not required (daemon administration)
- Validation: `tests/daemon_lifecycle.rs`, `tests/daemon_runtime_paths.rs`
- Status: shipped (P2-U7, ticket #0120)

### LIF-03 Report daemon status, version, instance, and account health

- Classification: daemon administration
- Source anchor: none, new in this plan; entry point `mp daemon status`
- Daemon surface: `daemon.status` over `daemon.json`; each account's `stuck_turn`, the operation that has held its turn past the watchdog's threshold (PERSO-394), also in `diagnostic.health`
- GUI location: not required (daemon administration)
- Validation: `tests/daemon_lifecycle.rs` (the `--json` key set exactly), `tests/daemon_turn_watchdog.rs` (the WARN once past the threshold and the release line), `src/daemon/server.rs` (`a_turn_held_past_the_threshold_is_in_the_status_and_the_health`), `src/daemon/lifecycle.rs` (`a_stuck_turn_is_named_with_its_operation_and_how_long`)
- Status: shipped (P2-U7, ticket #0120)

### LIF-04 Stop the daemon gracefully

- Classification: daemon administration
- Source anchor: none, new in this plan; entry point `mp daemon stop`
- Daemon surface: `daemon.stop {grace_secs?}`, answering with what is still in flight and reporting through a `daemon.stopped` notification what did not settle
- GUI location: not required (daemon administration)
- Validation: `tests/daemon_shutdown.rs` (12 rows over a real socket), `tests/daemon_lifecycle.rs`
- Status: shipped (P2-U7, ticket #0120); made graceful by P6-U4, ticket #0125
- Note: the eight shutdown steps and the `--grace-secs` flag are P6-U4's; `mp daemon stop` exits 0 whether or not everything settled.

### LIF-05 Restart the daemon explicitly

- Classification: daemon administration
- Source anchor: none, new in this plan; entry point `mp daemon restart`
- Daemon surface: `daemon.stop` then a fresh start; exit code 3 names this command on an incompatible daemon
- GUI location: not required (daemon administration)
- Validation: `tests/daemon_lifecycle.rs` (`restart_yields_a_new_instance_id`)
- Status: shipped (P2-U7, ticket #0120)
- Note: also invoked by the GUI mismatch screen after user confirmation, which offers it only when the daemon is not the newer side (PERSO-277).

### LIF-06 Install or remove the login-start service

- Classification: daemon administration
- Source anchor: none, new in this plan; entry points `mp daemon install-service` and `mp daemon uninstall-service`
- Daemon surface: none, and deliberately so: the commands write a systemd user unit or a launchd user agent themselves, and the file they write is what starts a daemon, so there is nobody to ask
- GUI location: not required (daemon administration)
- Validation: `tests/daemon_service.rs` over `tests/fixtures/service/`; contract in ticket #0125 (P6-U5)
- Status: routed (P6-U6)
- Note: the launchd half cannot be smoke-tested on the machine this project is developed on; the plist is pinned as a fixture and the live check is owner action on macOS, still outstanding.

### LIF-07 Health and support diagnostics

- Classification: diagnostics and maintenance
- Source anchor: none, new in this plan
- Daemon surface: `diagnostic.health`, `diagnostic.logs`, `diagnostic.log_path` and `diagnostic.support_bundle`, fronted by `mp daemon health`, `mp daemon logs` and `mp daemon support-bundle` under the `daemon` subtree; the non-`ok` checks also fill `state.bootstrap`'s `diagnostics` array and travel as the `diagnostic.check_changed` event
- GUI location: the desktop's health banner lines under the connection banner, one per check that is not `ok`, from the snapshot and `diagnostic.check_changed`, each also a line in the activity log (clients/desktop/docs/shell.md, "Health checks")
- Validation: `tests/daemon_diagnostics.rs`, `clients/tui/src/diagnostics_tests.rs` and `clients/desktop/src/app/health.test.ts` with `src/components/shell/health.test.tsx`; contract in ticket #0125 (P6-U7)
- Status: routed (P6-U8)
- Note: the support bundle is a directory of five files rather than an archive, because this tree links neither `tar` nor `flate2`, and every secret value the configuration carries is struck from every file in it.

### LIF-08 On-demand automatic start from any normal client

- Classification: daemon administration
- Source anchor: none, new in this plan
- Daemon surface: the client spawns `mp daemon run` and waits for readiness; exit code 4 on failure
- GUI location: not required (daemon administration)
- Validation: `tests/daemon_autostart.rs`
- Status: shipped (P4-U2, ticket #0123)
- Note: excludes the lifecycle commands themselves and the commands that read no domain state (`ACC-04`, `OBS-06`).

## Migration-only surfaces

### MIG-01 Report what remains of the file-era `.md` tree and import its drafts

- Classification: migration-only
- Source anchor: `mp util cutover [--account] [--dry-run]`, `src/main.rs`, `src/cutover.rs`
- Daemon surface: `config.cutover` as an `operation.*`
- GUI location: not required (migration-only)
- Validation: unit tests in `src/cutover.rs`, `tests/daemon_admin_slice.rs` (`mp_cutover_matches_the_oracle`)
- Status: routed (P4-U14)
- Note: P4-U14 took the first of the two options this row offered; the client-side one is gone, because after the cutover the daemon owns the data directory and the drafts index the import writes into.
- Note: assigns an `id:` field to any draft lacking one so it becomes addressable by selector, names the dead mailbox directories, prints the command that removes them, and deletes nothing itself, while `--dry-run` writes not even the `id:` field.

### MIG-02 Signature migration from the `[accounts.signatures]` TOML block into signature files

- Classification: migration-only
- Source anchor: `migrate_config_signatures` (`src/signatures.rs:265`), with the default recorded in `state.json`
- Daemon surface: runs in the daemon startup sequence after the cutover
- GUI location: not required (migration-only)
- Validation: unit tests in `src/signatures.rs`
- Status: not started

### MIG-03 Store schema migration at account-runtime start

- Classification: migration-only
- Source anchor: `src/store/schema.rs`
- Daemon surface: runs inside the daemon at account-runtime start, so no client performs it
- GUI location: not required (migration-only)
- Validation: `tests/store_ingest_integration.rs`
- Status: not started

### MIG-04 Legacy config-directory migration

- Classification: migration-only
- Source anchor: `migrate_legacy_config_dir` (`src/config.rs:668`), called from `src/main.rs:1672` on every command
- Daemon surface: runs once in the daemon startup sequence, before the first configuration load
- GUI location: not required (migration-only)
- Validation: unit tests in `src/config.rs`
- Status: not started
- Note: an explicit `MAILYPOPPINS_CONFIG_DIR` (`src/config.rs:606`) suppresses the fallback, which is why it belongs to daemon identity and not only to startup; identity is the pair with `MAILYPOPPINS_DATA_DIR` (`src/config.rs:1099`) and a mismatch is refused at the handshake (`ANO-14`).

## Anchor corrections

Every anchor above was resolved against the tree at `f8af44b`.
Three moved or were imprecise in the plan's inventory and are corrected here.

- `ACC-11`: the `{{SIGNATURE}}` marker is not in `src/signatures.rs`; the splice and strip logic lives at `src/send.rs:185-268`, with the preview substitution at `clients/tui/src/ui/preview.rs:71`.
  `src/signatures.rs` holds the file and default lookup only.
- `MSG-08`: `queue_mark_open_read` is defined at `clients/tui/src/app/mod.rs:1230`; `clients/tui/src/app/keys.rs` calls it (lines 322 and 336), which is what the inventory's wording describes.
- `OBS-07`: there is no `[theme]` config section; `theme` is a top-level key (`src/config.rs:25`).
  `clients/tui/src/theme.rs` resolves.

The `clients/tui/src/app/keymap.rs` anchors were resolved again on 2026-10-22, each at the line that holds its key string.
`ACC-10`'s signature files are `crates/mp-core/src/signatures.rs`, resolved against the tree of M4 (#0131).

`RD-05` has no resolvable anchor by design: `clients/tui/src/images.rs` was deleted when #0109 retired the capability.

`SYN-15` cites `src/outbox.rs:1401` for `drain_guarded`, which is correct; `drain_guarded_at` begins at line 1414, and `SYN-09`'s `src/outbox.rs:1422` points at the lock acquisition inside it.
Both resolve as written.

## Capabilities the inventory does not name

Cross-reading `docs/baselines/pre-daemon/cli-help.txt` (every subcommand of every command) and `docs/baselines/pre-daemon/tui-keys.json` (92 bindings across 10 sections) against the entries above leaves no unnamed CLI surface.
Three key surfaces are only implicitly covered.

- `Esc` in the MESSAGE context, which clears the selection and returns to the list, falls under `MSG-06` without being named there.
  The desktop's Escape clears the marks before the selection (M2).
- Half-page `d/u` in the SERVER SEARCH and ACTIVITY LOG overlays sits outside `LST-02`, which names half-page scrolling for the list and body panes only.
- `Tab` inside the SERVER SEARCH overlay switches focus between the result list and the query field, which is overlay-internal focus rather than the global pane cycling of `MBX-06`.

The overlay-internal keys `mp util dump-keys` cannot see are inventoried by P0-U2 in `docs/baselines/pre-daemon/manual-keys.md` (`ANO-2`) rather than here.
