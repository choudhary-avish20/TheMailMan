# TheMailMan

TheMailMan is an iOS mail client in development for people who manage several email accounts. The goal is to make switching inboxes easy and keep the active account visible, from opening a message to choosing the address you send from.

**Current status:** The Rust sync engine and command-line client work with a local Dovecot server. You can sync folders, read cached messages, and search offline. The iOS app, hosted API, Gmail integration, and sending are planned.

## What v1 will do

- Switch between Yahoo, iCloud, and Gmail from an account sidebar.
- Browse each account’s folders and refresh its message list.
- Read plain-text and HTML email with remote content blocked by default.
- Search the selected account by sender, subject, or message text.
- Compose a message and choose which account sends it.

## Tech stack

| Component | Technology | Status |
| --- | --- | --- |
| Sync engine and CLI | Rust, Tokio, `async-imap` | Implemented |
| Local storage and search | System SQLite library with FTS5 | Implemented |
| MIME decoding and HTML cleanup | Python 3 standard library | Implemented |
| Remote IMAP connections | OpenSSL 3, app-specific passwords | iCloud verified live, Yahoo supported but unverified |
| Local testing | Docker and Dovecot, Python fixtures | Implemented |
| Sending and Gmail access | SMTP, OAuth 2.0, XOAUTH2 | Planned |
| Hosted API | Rust web service on Azure, deployed with Docker Compose | Planned |
| iOS app | Swift, SwiftUI, Keychain | Planned |

## Try the CLI

The current development environment is macOS. Building requires a recent Rust toolchain with Cargo and the system SQLite development library. Run these commands from the repository root.

### Check the build

```sh
cargo build --locked -p mailman-cli
target/debug/mailman-cli list-folders fixtures/folders.txt
```

The fixture command reads a file and prints four folders, including `Projects/College`. It works without Docker or an email account.

### Use an existing iCloud mailbox on macOS

```sh
bin=target/debug/mailman-cli
db="$HOME/.mailman/icloud.sqlite3"
"$bin" sync "$db"
```

Enter the app-specific password at the hidden prompt on the first sync. After a successful remote fetch, the CLI saves it in macOS Keychain. Subsequent syncs reuse it. macOS may request permission to access the item. If lookup fails, the CLI prompts for this sync only and skips saving. Databases with the same provider and username share the credential. Mail remains in the local SQLite database.

To replace a password, run `"$bin" forget-password "$db"` and sync again. Forgetting removes the local Keychain entry and leaves messages intact. It does not revoke the password with the provider. Other platforms continue to prompt on each remote sync.

### Sync a disposable mailbox

With Docker running, start Dovecot in one terminal. The test configuration allows a disposable login on the Mac’s loopback interface.

```sh
docker run --rm --name mailman-imap-check \
  -p 127.0.0.1:1144:31143 \
  -e USER_PASSWORD='{PLAIN}mailman-local-test' \
  -v "$PWD/fixtures/dovecot-local.conf:/etc/dovecot/conf.d/99-mailman-local.conf:ro" \
  dovecot/dovecot:latest
```

In a second terminal, add one sample email to the fresh inbox using Python 3.

```sh
python3 - <<'PY'
from email.message import EmailMessage
from imaplib import IMAP4

message = EmailMessage()
message["From"] = "alex@example.com"
message["To"] = "fixture@example.com"
message["Subject"] = "Weekend plans"
message.set_content("Meet at the library on Saturday.")
message.add_alternative("<p>Meet at the library on <strong>Saturday</strong>.</p>", subtype="html")

with IMAP4("127.0.0.1", 1144) as client:
    client.login("fixture", "mailman-local-test")
    status, response = client.append("INBOX", None, None, message.as_bytes())
    if status != "OK":
        raise RuntimeError(response)
PY
```

Sync twice against the same temporary database. A fresh database defaults to the local fixture account.

```sh
db="$(mktemp -d)/mailman.sqlite3"
bin=target/debug/mailman-cli
"$bin" sync "$db"
"$bin" sync "$db"
"$bin" list "$db"
"$bin" search "$db" weekend saturday
```

The first sync should fetch one body. The second should report `Message bodies fetched: 0`. The search matches both terms across the subject and body. Use the folder and UID from the result to read the message. For example, if the UID is `1`:

```sh
"$bin" show "$db" INBOX 1
"$bin" show "$db" INBOX 1 --html
```

The default view prints headers and plain text. The `--html` option prints the sanitized markup. Stop Dovecot with **Ctrl+C** in the first terminal. You can still browse and search the cached mail in the second terminal.

## Repository layout

| Path | Purpose |
| --- | --- |
| [crates/sync-core](crates/sync-core/) | IMAP sessions, incremental sync, message decoding, SQLite storage, and search |
| [crates/cli](crates/cli/) | Command parsing and terminal output |
| [crates/server](crates/server/) | Placeholder for the hosted API |
| [fixtures](fixtures/) | Local mail fixtures, Dovecot configuration, and standalone IMAP check |

## Development checks

The workspace tests use Python 3 for MIME decoding. They run without a live mailbox.

```sh
cargo fmt --all -- --check
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```
