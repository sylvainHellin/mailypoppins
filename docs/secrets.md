# Secrets storage

mailypoppins stores SMTP/IMAP passwords and Graph token caches encrypted at
rest with a key derived from the host machine ID and the current user's UID.
There is no prompt at runtime, no GPG dependency, and no Keychain ACL to
break across rebuilds.

## Threat model

What this protects against:

- **Backup leakage.** A Time Machine snapshot, an iCloud Drive sync, a
  Dropbox folder, an `rsync` to a NAS, or an accidental `git add ~/.config`
  cannot be decrypted on any machine other than the one that wrote it. The
  ciphertext is a sealed bag of bytes anywhere else.
- **Cross-machine `cp -a`.** Same property: copying the secrets file to
  another machine yields a file that no longer decrypts.
- **Casual local snooping.** `cat secrets.enc` shows ciphertext, not a
  TOML map of plaintext passwords.

What this does **not** protect against:

- An attacker running as the same user on the same machine. Such an
  attacker can attach a debugger to the running TUI process and dump the
  in-memory passwords, drive `Mail.app` via AppleScript, read
  `~/Library/Mail/`, exfiltrate browser cookies, etc. There is no defense
  against same-user execution short of biometric-gated Secure Enclave keys
  (which we deliberately reject for UX reasons).
- A malicious wholesale clone of the disk image including the TPM /
  IOPlatformUUID hardware (e.g. by an evil-maid attack with physical
  access). This is well outside the threat model for a personal CLI.

In short: the encrypted file is roughly `chmod 600 secrets.toml` against a
local attacker, and strictly stronger against any kind of off-machine
leakage. The UX and operational properties are dramatically better than
either Keychain (rebuild churn) or `pass` (GPG dependency).

## Key derivation

```
machine_id = <Linux: /etc/machine-id> | <macOS: IOPlatformUUID via ioreg>
ikm        = machine_id || u32_le(getuid()) || b"mailypoppins-v1"
key        = HKDF-SHA256(ikm, salt = b"mailypoppins-secrets", info = b"")[..32]
```

The `machine-uid` Rust crate handles the platform-specific machine-ID
read. WSL behaves like Linux (uses `/etc/machine-id`).

## The login gate's key

The login gate keeps the passwords and refresh tokens a server refused as
HMAC-SHA256 in `<data_dir>/login-holds.json` (PERSO-309,
[architecture.md](architecture.md)). The key is 32 random bytes that only
the active secrets backend holds, base64 under the name `login-gate-key`:
an entry of the encrypted file, or an entry of the profile's keyring
service. Testing a password guess against the file therefore takes what
reading the password itself takes: the machine ID and the uid for the
encrypted file, the unlocked keyring for the keyring. Nothing derived from
the machine ID alone keys it, so with the keyring backend a copy of the
disk tests no guess.

The daemon reads the key when it starts and makes one when the backend
holds none, which it stores with the first refusal it keeps; a daemon that
meets no refusal stores nothing. The name is no account's
(`imap-password-<account>`, `smtp-password-<account>`), no command lists or
exports the entries of a backend, and a support bundle copies neither the
secrets file nor `login-holds.json`.

A lost key loses what the file kept, the holds and the counts of refusals,
and no password and no mail. The daemon that starts next reads or makes
another key, finds the file written under a key it does not have, logs
`[login-gate] starting with no refused logins: ... was written under another
key than the one the secrets backend holds now`, starts with no hold and
removes the file at that start. A stored password a server refused before
is then sent again, up to three times, as at every start before the holds
were kept. The key is lost:

- with the keyring backend on Linux at every reboot, and after a logout
  once the persistent keyring expired, since the kernel keyring lives in
  memory (below): the passwords are gone with it and are set again anyway;
- when the secrets file no longer decrypts (a restore onto another machine,
  a new machine ID), the case `mp config reset-secrets` exists for: the key
  was in that file;
- when the data directory is copied to another machine without the secrets.

`mp config reset-secrets` itself loses no key that could still be read. It
runs in the daemon, which holds the key in memory, and it changes nothing
about what a server refused: the list stays as it is, in memory and in the
file. With the encrypted file, which the reset removes, the daemon puts the
key back with the next refusal it keeps, and at once when it holds one; the
keyring is not touched by the reset, so there the key stays. The same
password entered again after the reset keeps its count and is asked at
once, and a different one ends the row, as any replaced password does.

With the encrypted file, while the daemon holds a refused login, every
reset is therefore followed
at once by a new `secrets.enc` whose one entry is `login-gate-key`: the
file is back after each reset, and the next reset removes it and lists it
again. It holds no password. The daemon does this after a reset that failed
on a file it could not remove as well (a token cache), since the secrets
file is the first thing a reset removes. A reset refused for its parameters
(`config.reset_secrets` takes none) removes nothing and does nothing: no
file is written, and no secrets backend is opened. A reset in a daemon with
no configuration, or with one that does not load, removes the files and
opens no secrets backend either, so that daemon still takes the backend its
first configuration names, `secrets_backend = "keyring"` included.

The reset is the one exception to the rule above, that testing a guess
takes what reading the password takes, and it is an accepted one. With the
encrypted file the passwords are gone after a reset, but the rows the daemon
holds stay in `login-holds.json`, each the HMAC of a password a server
refused, and their key is in the new `secrets.enc`. A locked account refuses
the correct password, so such a row can be of the password that is still
the account's. Someone who can read both files and knows the machine ID and
the uid can therefore still test password guesses offline after the reset,
although no password is stored any more. That lasts until the row is
dropped: when a login of it stores another password and dials with it, when
the server takes the password, or 30 days after its hold ended. It is the
cost of a reset that keeps the holds. With the keyring backend a reset
removes no password and exposes nothing new.

A secrets file that no longer decrypts has lost the key already. The daemon
that starts over it opens no secrets backend, reads no kept refusal and
holds its list in memory, so the schedule of a password refused before
started over at that start. The reset is where it is kept again: the daemon
takes the key it has hashed under since its start for the list's (a login
may have asked the gate before any backend was open, as a Graph account's
first sync does), replaces the `login-holds.json` it could not read with
what it holds, removing it when it holds nothing, and keeps every refusal
from then on, also when that reset failed after removing the file.

A keyring that cannot be read when the daemon starts (a locked one) leaves
the refused logins in the daemon's memory until its next start, logged once
as `[login-gate] the refused logins are kept in memory only: <reason>`. A
secrets file that cannot be decrypted opens no backend at all, so the list
is in memory until `mp config reset-secrets` (above). The daemon begins to
keep its list at three moments only: its start, the reload that brings it
its first configuration, and a reset. A backend that some other call opens
on the way (a password stored in a daemon that had no configuration, or
whose backend did not open at its start) begins nothing: the refused logins
stay in memory, and no `login-holds.json` is written, until the next
reload, reset or start. The key the daemon has hashed under since its first
login is then given to a backend that holds none; a backend that holds
another key leaves the list in memory until the next start, with the same
log line. A backend that takes no new key keeps the rows out of the file,
tried again every 30 seconds. No daemon fails to start over
any of these. The daemon reads the key on a blocking
thread, before it binds its socket and before any login, so a keyring that
answers slowly delays the start and holds no runtime thread.

A profile has its own secrets and its own data directory, so its own key
and its own list, and it cannot be given another's: a profile beside
`$MAILYPOPPINS_DATA_DIR` or `$MAILYPOPPINS_CONFIG_DIR` is refused at launch.
On the default profile, two configuration directories pointed at one data
directory hold two encrypted files and so two keys for one list: each
start then finds the list written under another key and starts with no
hold.

## File layout

```
offset  size  contents
------  ----  --------
0       5     magic    = b"MPSEC"
5       1     version  = 0x01
6       12    nonce    (CSPRNG-generated per write)
18      ..    ciphertext_with_tag (ChaCha20-Poly1305)
```

The plaintext is a TOML document of the form:

```toml
[entries]
"smtp-password-tum"      = "..."
"imap-password-tum"      = "..."
"smtp-password-personal" = "..."
```

The same crypto helpers (`secrets::encrypt_blob` / `secrets::decrypt_blob`)
are reused by `oauth2.rs` to encrypt Graph token caches at
`<mailypoppins_data_dir>/tokens/<account>.enc` (raw blob format -- the plaintext is
JSON, not TOML, but the wrapping is identical).

## What the errors say

Each error a user can meet between `mp config init` and a login names what happened and the command that fixes it (PERSO-199, pinned by `tests/secrets_smoke.rs` and the unit tests in `crates/mp-core/src/secrets.rs`):

```
No SMTP password is stored for account 'tum'. Run `mp config set-password smtp --account tum`.
No IMAP password is stored for account 'tum', nor an SMTP password to fall back to. Run `mp config set-password --account tum`.
No SMTP password is stored for account 'tum' in the system keyring (service 'mailypoppins'). Run `mp config set-password smtp --account tum`.
Could not read the SMTP password of account 'tum' from the system keyring: <the keyring's reason>. Unlock the system keyring (on macOS, the login Keychain) and retry, or set `secrets_backend = "encrypted-file"` in /home/me/.config/mailypoppins/config.toml and restart the daemon (`mp daemon restart`), then store the password again.
Could not read this machine's ID, from which the encrypted secrets file's key is derived (<reason>). To store passwords, create /etc/machine-id (`sudo systemd-machine-id-setup`), or set `secrets_backend = "keyring"` in /home/me/.config/mailypoppins/config.toml and restart the daemon (`mp daemon restart`).
```

On a named profile every command carries `--profile <name>`, the configuration named is the profile's (`~/.config/mailypoppins/profiles/<name>/config.toml`), and the keyring service is `mailypoppins-<name>`.
The `/etc/machine-id` advice is printed on Linux only.
With no configuration at all, the first line a command prints says to run `mp config init`, and no password is mentioned.

## Recovery

If the secrets file becomes undecryptable (you restored from a backup onto
a new machine, the kernel handed out a new machine-id, or the file got
corrupted), every command that needs a password will fail with:

```
Cannot decrypt secrets store at <path> (<reason>). This usually means the file was created on a different machine or by a different user. Run `mp config reset-secrets` to wipe and re-enter passwords.
```

`mp config reset-secrets`, which that refusal does not stop:

1. Confirms the destructive operation interactively.
2. Removes `~/.config/mailypoppins/secrets.enc`.
3. Removes all `*.enc` files under `<mailypoppins_data_dir>/tokens/`.
4. Walks each configured `[[accounts]]` and re-prompts for SMTP / IMAP
   passwords. For Graph accounts, prints a hint to re-run
   `mp config oauth2-login --account <name>`.

A daemon that holds a refused login at that moment writes a new
`secrets.enc` at once, after every reset, with the key of
`login-holds.json` as its one entry (see "The login gate's key"); the
passwords entered next join it.

## Opting into the OS keyring

Power users can switch to the OS keyring by adding to
`~/.config/mailypoppins/config.toml`:

```toml
secrets_backend = "keyring"
```

This swaps the storage at startup. There is no automatic migration: you
will need to re-set passwords via `mp config set-password --account <name>`
(add `smtp` or `imap` when the two differ) after flipping the switch.
A running daemon that has already opened its backend refuses a `config.reload` that flips `secrets_backend` (`-32007`, "restart the daemon to apply"), so run `mp daemon restart` after the edit.

The keyring service name is `mailypoppins`, and `mailypoppins-<name>` on a named profile (`mp --profile <name>`), so a profile keeps its passwords apart from the default profile's even for an account of the same name.
It was `email-cli` before #0022, so on the default profile a lookup that misses under `mailypoppins` retries under `email-cli` and nobody who opted in before the rename loses access to a stored password.
A profile reads and writes under its own service alone, never under `mailypoppins` or `email-cli`.
Writes go to `mailypoppins` only, so the next `mp config set-password` moves the credential across and leaves a stale, harmless `email-cli` entry behind.
Clear those by hand if you want them gone (Keychain Access on macOS, `keyctl` from keyutils on Linux).

The OS keyring is the login Keychain on macOS and the kernel keyring (keyutils, the `keyring` crate's `linux-native` store) on Linux and WSL, not the Secret Service: it needs no desktop session or D-Bus, which is why `tests/secrets_smoke.rs` runs the keyring backend headless on Linux.
The kernel keyring lives in memory: a reboot clears it, and after a logout it lasts only as long as the user's persistent keyring (a few days by default, `/proc/sys/kernel/keys/persistent_keyring_expiry`).
On Linux, a password stored in the keyring has to be set again after every reboot, so the encrypted file is the better choice there for anything but a throwaway setup.

On macOS, the keyring backend will re-prompt for every keychain item every
time the binary is rebuilt with a different code-signing identity (which
`cargo install` produces by default). It is a fine choice for end users
installing a stably-signed Homebrew artifact, and a poor choice for active
local development. The encrypted file backend is the right default until
release signing is set up.
