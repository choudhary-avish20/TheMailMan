# Unified Mail App Roadmap

Dec 9, 2026 · @Avish

## Decisions locked in

The plan builds the sync engine first as a Rust command-line tool on your Mac, then moves it onto an Azure server, then adds the iOS app.

| Area | Decision |
| --- | --- |
| Platform | iOS first; macOS later from the same SwiftUI code |
| Sync engine | Rust library, proven through a CLI before any server or app exists |
| Server | Rust, on an Azure for Students VM; SQLite with FTS5 search |
| Stored mail | Headers and text bodies mirrored; attachments fetched on demand |
| Account order | Yahoo and iCloud first, Gmail next, personal domain later |
| Gmail | IMAP with OAuth: testing mode first, then published but unverified |
| Push notifications | Not in v1 |
| v1 scope | Account sidebar, per-account mail list, read, send from a chosen account, search |

&#91;embedded content: roadmap · 6 phases, each ending in a gate\]

Each phase ends in a gate you can test before starting the next; the Azure credit clock starts only at Phase 3.

## Phase 0: Foundations (2 to 3 weeks)

This phase gets Rust, the repo and a safe test mail server in place so Phase 1 never touches your real inbox.

- Learn the Rust basics you need: ownership, error handling, async with Tokio.
- Create a monorepo with separate crates for the sync core, the CLI and the server; the iOS app joins later.
- Run a local Dovecot (or similar) mail server in Docker with fixture mail for testing.
- Spend one day comparing IMAP crates against the local server; async-imap, mail-parser and lettre are candidates from memory, so check their maintenance first.
- Use SQLite for local storage.

**Exit gate:** the CLI connects to the local server and lists its folders.

### Local check

Run `python3 fixtures/imap_server.py` in one terminal. In another, run
`cargo run -p mailman-cli -- list-imap-folders 1143`. The CLI logs into the
loopback fixture over TCP and lists its four folders. The regular
`list-folders fixtures/folders.txt` command reads the same data from disk.

Rust links to the system SQLite library for the local Phase 1 milestone.
The sync engine batches writes in a transaction and does database work off
Tokio's async executor. FTS5 was verified with the local SQLite CLI and
will also need verification with the Rust build when search is added.

### Full-server compatibility check

`async-imap` 0.12 is selected for Phase 1. Its Tokio transport fits the
existing async CLI and exposes folder listings as a stream. The stable
`imap` crate is a synchronous alternative. `mail-parser` handles message
parsing and `lettre` handles sending, so neither replaces the IMAP client.

With Docker running, start a disposable Dovecot container from the project
root. The host port is bound to loopback and the password is for this test
only.

```sh
docker run --rm --name mailman-imap-check \
  -p 127.0.0.1:1144:31143 \
  -e USER_PASSWORD='{PLAIN}mailman-local-test' \
  -v "$PWD/fixtures/dovecot-local.conf:/etc/dovecot/conf.d/99-mailman-local.conf:ro" \
  dovecot/dovecot:latest
```

In another terminal, run the standalone Rust client. It must log in and
print `INBOX` before we adopt the crate for Phase 1.

```sh
cargo run --manifest-path fixtures/imap-check/Cargo.toml
```

**Phase 0 complete.** The Python fixture check passed, and the standalone
Rust client logged into local Dovecot and listed Drafts, Junk, Sent, Trash,
and INBOX.

## Phase 1: Sync core and CLI (6 to 8 weeks)

This is the hardest phase: a correct, incremental sync of Yahoo and iCloud into a local SQLite database.

- Connect to Yahoo and iCloud with app-specific passwords.
- Track UIDs and UIDVALIDITY per folder, and handle a UIDVALIDITY change by resyncing that folder.
- Initial sync newest first (headers and text bodies), then incremental sync.
- Detect flags, deletions and moves made on other devices.
- Schema: accounts, folders, messages, bodies, sync state, plus an FTS5 index.
- CLI commands: add-account, sync, list, show.

**Exit gate:** both accounts sync into SQLite, and a repeat sync with no changes finishes in seconds.

### First milestone: local inbox to SQLite

Start the disposable Dovecot container using the Phase 0 command above. Use
a fresh container for a reproducible message count. In a second terminal
at the project root, seed its inbox once:

```sh
python3 - 1 2 <<'PYTHON'
import sys
from email.message import EmailMessage
from imaplib import IMAP4

with IMAP4("127.0.0.1", 1144) as imap:
    imap.login("fixture", "mailman-local-test")
    for n in sys.argv[1:]:
        message = EmailMessage()
        message["From"] = "fixture@example.com"
        message["To"] = "fixture@example.com"
        message["Subject"] = f"MailMan fixture {n}"
        message.set_content(f"Test message {n}.")
        status, response = imap.append("INBOX", None, None, message.as_bytes())
        if status != "OK":
            raise RuntimeError(response)
PYTHON
```

Pick a fresh database and run the same command twice:

```sh
db="$(mktemp -d)/mailman.sqlite3"
cargo run --locked -p mailman-cli -- sync "$db"
cargo run --locked -p mailman-cli -- sync "$db"
sqlite3 "$db" 'SELECT uid_validity, uid, subject, body FROM local_inbox_messages ORDER BY uid DESC;'
```

The first run should report `2 stored, 2 new` and the second
`2 stored, 0 new`. The `Message bodies fetched` line should report 2 and
then 0. The SQL query should show two subjects and their bodies.

To verify a new arrival, rerun the seeding block with
`python3 - 3 <<'PYTHON'` as its first line. Keep the same database and run
sync twice. Expect 3 stored with 1 body fetched, then 3 stored with 0 bodies
fetched.

The CLI uses a read-only IMAP session. It lists UIDs on each run, downloads
only messages missing from the current UIDVALIDITY, and removes rows for
UIDs absent from the server. If UIDVALIDITY changes, it fetches the full
inbox before replacing the previous generation in one SQLite transaction.
Rust reads and writes SQLite directly, including databases created by the
previous importer. The system SQLite development library is required at
build time and is available in the macOS SDK. Python's standard library
still decodes MIME for newly fetched messages.

The same sync mirrors persistent IMAP flags, including read (`\Seen`),
starred (`\Flagged`), and server keywords. It fetches flag metadata for
existing messages without downloading their bodies. You can inspect those
flags with `SELECT uid, subject, flags FROM local_inbox_messages;`.
The CLI now mirrors every selectable folder on the disposable server.
SQLite keys messages by folder, UIDVALIDITY, and UID. The source and
destination of a move are reconciled in the same database transaction.
A moved message is fetched under its destination UID on the next sync.

```sh
sqlite3 "$db" 'SELECT name, uid_validity FROM local_folders ORDER BY name;'
sqlite3 "$db" 'SELECT folder, uid, subject, flags FROM local_messages ORDER BY folder, uid DESC;'
```

Existing inbox databases migrate automatically. The
`local_inbox_messages` query still works as an inbox-only view. Real
account connections and the CLI commands for browsing stored mail are
still open.

## Phase 2: Send, search and Gmail (4 to 6 weeks)

The CLI gains every v1 capability except the interface, and Gmail joins as the third account.

- Send through SMTP with a chosen from-account; save a copy to Sent where the provider does not do it automatically.
- Search from the CLI over the FTS5 index, per account.
- Store each message body as both sanitised HTML and plain text.
- Gmail: create the Google Cloud project, run the OAuth flow from the CLI, connect over IMAP with XOAUTH2, and store refresh tokens securely.

**Exit gate:** you send from all three accounts, find old mail by search, and Gmail has synced for a week without manual re-authentication.

## Phase 3: Server on Azure (4 to 6 weeks)

The Azure student subscription starts here, since its credits expire 12 months after sign-up.

- Wrap the sync core in a Rust web server (axum is the likely choice) with an API for accounts, folders, paged message lists, message bodies, search, send and a change feed.
- Authenticate each device with a revocable token over HTTPS, with a Let's Encrypt certificate.
- Run it with Docker Compose on a small VM, so moving hosts later is a copy and a redeploy.
- Encrypt stored passwords and OAuth tokens, keep the key off the data disk, and lock the VM down (SSH keys only, firewall).
- Take automatic snapshots plus an encrypted off-site backup, and restore one once to prove it works.
- Measure memory against the VM's 1 GB limit.

**Exit gate:** a command-line client on your phone's network reaches the API over HTTPS, lists mail, and the server survives a restart.

## Phase 4: iOS app v1 (8 to 10 weeks)

A SwiftUI app that is a thin client over the server API, covering exactly the v1 scope.

- Sidebar to switch accounts; each account shows only its own mail.
- Paged message list with pull-to-refresh, which asks the server to sync.
- Message view that renders HTML in a web view with remote content blocked by default.
- Compose screen with a from-account picker.
- Search.
- Device token stored in the Keychain.
- Decide on the $99 a year Apple Developer account before this phase: from memory, free Apple ID builds expire after 7 days.

**Exit gate:** every v1 feature works on your own iPhone against the Azure server.

## Phase 5: Hardening and daily use (about 4 weeks)

You run the app alongside Apple Mail first, then drop Apple Mail.

- Fix what real use exposes: large messages, odd encodings, slow folders, error states.
- Handle expired Gmail authorisation with a clear prompt in the app.
- Add simple logging and an uptime check on the server.
- Repeat the backup restore drill.
- Around month 10 of the Azure year, decide whether to renew, move to a cheap VPS or move to a home server.

**Exit gate:** two weeks as your only mail client with no fallback to Apple Mail.

## Gmail auth path beyond test tokens

Publishing the OAuth app to production ends the 7-day token expiry, and for a one-user app you can stay unverified. Google's own guidance calls that unverified published state strongly discouraged, so keep a fallback.

1. **Phase 2, testing mode.** Create the Google Cloud project as External. Tokens issued in testing mode expire after seven days, so expect weekly re-authentication while developing ([Google: app audience](https://support.google.com/cloud/answer/15549945?hl=en)).
2. **End of Phase 2, publish to production.** Refresh tokens then generally last until revoked or unused for a long stretch, typically around six months ([Google: setup guide](https://developers.google.com/health/setup)). Sync Gmail regularly so the token is never idle.
3. **Accept the unverified warning.** Google shows a warning screen and caps an unverified app at 100 users over its lifetime. One user fits well inside that ([Google: production readiness](https://developers.google.com/identity/protocols/oauth2/production-readiness/overview)).
4. **Why not full verification.** IMAP needs the broad `https://mail.google.com/` scope, which Google treats as restricted and which requires verification with a security assessment ([Google: verification FAQ](https://support.google.com/cloud/answer/13463817?hl=en-uk)). That route is built for distributed apps and is not realistic here.
5. **Fallbacks if Google tightens the rules.** An app password for Gmail if your account still allows one (from memory, unverified), or the Gmail API. Check the Cloud Console for a personal-use option too: one forum reply mentions one, which I could not confirm.

## Risks and open items

| Risk | Effect | Mitigation |
| --- | --- | --- |
| Rust learning curve | Phase 1 runs long | Time-box Phase 0; use well-known crates; keep the first sync simple |
| IMAP quirks per provider | Sync bugs and lost or duplicated mail | Local test server with fixtures, real accounts, raw session logs |
| Gmail token policy changes | Gmail stops syncing | Fallback to an app password or the Gmail API |
| Azure student offer changes or eligibility fails | Server loses its host | Docker Compose portability; decide the next host by month 10 |
| 1 GB of RAM on the VM | Out-of-memory crashes | SQLite, bounded caches, measure in Phase 3 |
| Credentials held on the server | A breach exposes every account | Encrypt at rest, key off disk, firewall, SSH keys only |
| iOS builds expire without a paid account | App stops launching | Decide on the $99 a year account before Phase 4 |

Open items to settle:

- [ ] Weekly hours available, which sets the real dates
- [ ] Whether Central India and a small VM size are allowed on your student subscription
- [ ] Which host and address will carry your personal domain mail
- [x] Select the IMAP crate after local testing (`async-imap` 0.12)

## v2 backlog

Nothing here ships in v1, but the server API and database should leave room for it.

- Unified inbox across accounts
- Archive, delete, move and flag actions
- Drafts and attachments management
- Conversation threading
- Rules, snooze and send later (these need the server running around the clock)
- Custom views and local tags, synced through the server
- Push notifications through APNs
- Personal domain mail account
- macOS app from the shared SwiftUI code
