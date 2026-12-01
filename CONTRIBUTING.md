# Contributing

This is a small personal project, but the build flow is documented here so anyone (including future-me on a fresh machine) can reproduce it.

## Building from source

```
cargo install --path .
```

On the Mac, `scripts/install-local.sh` pulls main, installs `mp`, rebuilds the desktop app around that same `mp` and restarts the daemon.
It refuses uncommitted changes to tracked files unless given `--allow-dirty`, and `--no-pull` builds the current checkout.

## Secrets

By default, mailypoppins stores SMTP/IMAP passwords and Graph tokens in a machine-bound encrypted file at `~/.config/mailypoppins/secrets.enc`.
There is no Keychain prompt during `cargo install` and no codesign setup required.
See [docs/secrets.md](docs/secrets.md) for the threat model, key derivation, and recovery procedure (`mp config reset-secrets`).

The OS keyring backend (the macOS Keychain, or the kernel keyring on Linux and WSL) is supported as an opt-in via `secrets_backend = "keyring"` in `~/.config/mailypoppins/config.toml`.
On macOS, the keyring backend will re-prompt every time the binary is rebuilt with a different code-signing identity (which `cargo install` produces by default).
For a smoother experience, stick with the default `encrypted-file` backend until signed releases are available.

## Tests

```
cargo test --workspace
```

All tests run offline in a few seconds, except the first run on a machine, which builds the parity oracle into `~/.cache/mp-oracle` and downloads the crates of the `pre-daemon` tag it needs.
See `AGENTS.md` for the testing conventions.

## Troubleshooting

- `Cannot decrypt secrets store on this machine`: the encrypted secrets file was created on a different host (machine ID changed) or by a different user.
  Run `mp config reset-secrets` to wipe the file and re-enter passwords.
- `Secrets store not initialized`: you have not configured any passwords yet.
  Run `mp config init` (fresh install) or `mp config set-password -A <name>` (one password for IMAP and SMTP; `imap` or `smtp` when they differ) to populate.
