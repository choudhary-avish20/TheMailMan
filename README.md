# TheMailMan

TheMailMan is an iOS mail client in development for people who manage several email accounts. The goal is to make switching inboxes easy and keep the active account visible, from opening a message to choosing the address you send from.

## Current status

The CLI and [local HTTPS API](crates/server/README.md) are available for development on macOS. The iOS interface and cloud deployment are still planned.

| Area | Verified | Remaining live checks |
| --- | --- | --- |
| iCloud | Sync, reading, search, Keychain reuse, Gmail delivery, Sent filing and attachment integrity | Yahoo delivery remains unconfirmed |
| Personal-domain mail | Custom host registration and account isolation with fixtures | Provider login, sending and cross-account search |
| Yahoo | Provider settings implemented | Optional when an app password is available |
| Local API | HTTPS over paired sockets, paging, device revocation, sync and restart with fixtures | Localhost listener and live iCloud requests |

Start with the [CLI build](#check-the-build) for an offline check or the [server test guide](crates/server/README.md#build-and-check) for disposable HTTPS tests. Neither requires a mailbox.

## What v1 will do

- Switch between iCloud, personal-domain mail, and eventually Yahoo from an account sidebar.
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
| Remote IMAP connections | OpenSSL 3, app-specific passwords | iCloud, configurable mail hosts and Yahoo |
| Local testing | Docker and Dovecot, Python fixtures | Implemented |
| Sending | Python smtplib, TLS, optional IMAP APPEND | Tested with local fixtures |
| Local HTTPS API | Rust mailbox workers, Python Uvicorn, libsodium | Local fixtures tested |
| iOS app | Swift, SwiftUI, Keychain | Planned |

## Try the CLI

Run commands from the repository root on macOS. The CLI build uses Rust, Cargo and system SQLite with FTS5. Live sync also needs Python 3 and OpenSSL 3 on your PATH.

### Check the build

```sh
cargo build --locked -p mailman-cli
target/debug/mailman-cli list-folders fixtures/folders.txt
```

The fixture command reads a file and prints four folders, including `Projects/College`. It works without Docker or an email account.

### Register a mailbox

Skip registration if the account already has a database. Use a separate database for each account. Run only the registration command for the account you want. Replace the examples with your full address and trusted provider hosts. The custom profile supports IMAP over TLS on 993 and SMTP with STARTTLS on 587 or implicit TLS on 465. It assumes the same address and password for both protocols.

```sh
mkdir -p "$HOME/.mailman"
chmod 700 "$HOME/.mailman"
bin=target/debug/mailman-cli
"$bin" add-account "$HOME/.mailman/icloud.sqlite3" icloud me@icloud.com
"$bin" add-account "$HOME/.mailman/domain.sqlite3" custom me@example.org imap.example.org smtp.example.org 587
"$bin" add-account "$HOME/.mailman/yahoo.sqlite3" yahoo me@yahoo.com
```

### Sync and read a registered mailbox

Use the database path you registered. Running sync with a fresh path creates a local fixture mailbox. The following example uses the iCloud profile.

```sh
bin=target/debug/mailman-cli
db="$HOME/.mailman/icloud.sqlite3"
"$bin" sync "$db"
"$bin" list "$db"
"$bin" list "$db" INBOX
"$bin" search "$db" "meeting notes"
```

Enter the app-specific password at the hidden prompt on the first sync. After a successful remote fetch, the CLI saves it in macOS Keychain. Subsequent syncs reuse it. macOS may request permission to access the item. If lookup fails, the CLI prompts for this sync only and skips saving. Databases with the same provider and username share the credential. Mail remains in the local SQLite database.

To replace a password, run `"$bin" forget-password "$db"` and sync again. Forgetting removes the local Keychain entry and leaves messages intact. It does not revoke the password with the provider. Other platforms continue to prompt on each remote sync.

### Send plain text

Set `db` to the selected account database. Use the registered address as the sender. The command accepts one recipient and reads the UTF-8 body from standard input. Running it submits real mail.

```sh
printf '%s\n' 'A test from TheMailMan.' | "$bin" send "$db" \
  --from me@icloud.com --to recipient@example.org --subject 'MailMan test'
```

The CLI prints the Message-ID, final SMTP DATA status, recognized queue ID when available, and QUIT status. A DATA response of 250 confirms server acceptance. Verify delivery separately in the recipient mailbox.

For iCloud the CLI checks `Sent Messages` for that Message-ID and appends the exact submitted message if absent. Use `--sent-folder "Folder Name"` to override the folder or enable filing for other providers. A delayed provider copy can still cause a duplicate. If filing or QUIT fails after acceptance, check the mailbox before sending anything else.

### Download a received attachment

Sync requests headers, MIME structure and readable text sections. It skips named or attachment-marked parts and binary payloads. Listing and downloading require a connection and a previously synced UID. Use the part number from the listing and specify a new output path.

```sh
"$bin" attachments "$db" INBOX 7
"$bin" fetch-attachment "$db" INBOX 7 2 "$HOME/Downloads/mailman-test.pdf"
```

The CLI checks folder UID validity and refuses to overwrite existing files. Downloads are decoded in memory. Sending attachments is outside the current CLI.

## Local HTTPS server

The server runs on `127.0.0.1`. It uses the same mailbox databases as the CLI and keeps its own encrypted credential vault. The CLI uses macOS Keychain. Cached email remains in ordinary SQLite files, so keep mailbox databases outside the repository.

Follow the [server guide](crates/server/README.md) for prerequisites, device tokens, certificate setup, periodic sync and the endpoint reference. The disposable localhost test uses temporary accounts and sends no real mail.

## Optional Dovecot test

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
| [crates/server](crates/server/) | Local HTTPS server and [test instructions](crates/server/README.md) |
| [fixtures](fixtures/) | Local mail fixtures, Dovecot configuration, and standalone IMAP check |

## Development checks

Workspace tests use Python 3.11+, Uvicorn with h11, libsodium and OpenSSL 3. See [server setup](crates/server/README.md) for prerequisites. They run without a live mailbox.

```sh
cargo fmt --all -- --check
cargo test --workspace --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```
