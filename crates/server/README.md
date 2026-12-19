# Local HTTPS API

The server listens only on 127.0.0.1. Uvicorn handles HTTP and TLS. The gateway checks device credentials and invokes a Rust worker for each mailbox operation through private pipes. The worker shares the CLI's SQLite store, MIME decoder, IMAP sync and SMTP submission code. Account paths come exclusively from local registration.

## Build and check

Run from the repository root with Rust, SQLite with JSON and FTS5, Python 3.11+, Uvicorn with h11, OpenSSL 3 and libsodium. The tests use Python's isolated mode, so install Python dependencies in a virtual environment if they are missing. On macOS the library lookup includes both Homebrew prefixes.

```sh
python3 -I -c 'import uvicorn, h11'
cargo build --locked --workspace
cargo test --locked --workspace
python3 -I -B crates/server/tests/https.py target/debug/mailman-server --localhost
```

If needed, install libsodium with `brew install libsodium` and Uvicorn with `python3 -m pip install uvicorn` inside your active virtual environment. The workspace tests use paired sockets. The last command starts the compiled server on a temporary loopback port, restarts it and verifies HTTPS using a disposable certificate. Both modes create temporary mailboxes and a scripted IMAP peer. Neither needs a real password or submits an email.

## Local mailbox setup

These examples use an existing iCloud CLI database. Registration adds tables and triggers for change tracking. Stop concurrent CLI syncs while registering. Run setup once per account. iCloud defaults to `Sent Messages`. To override it or enable filing on another provider, pass the folder name to `register` using `--sent-folder`.

```sh
umask 077
server=target/debug/mailman-server
"$server" init
"$server" register icloud "$HOME/.mailman/icloud.sqlite3"
"$server" password icloud
```

The hidden prompt accepts the app password. The server has an independent vault so it can restart without accessing a logged-in Mac Keychain. Repeat `password icloud` to rotate it. The service registry defaults to `~/.mailman/server/service.sqlite3`. The libsodium secretbox key defaults to `~/.mailman-keys/server.key`. A different location can be passed with `--key PATH` before each subcommand. Keep the key separate from mailbox files and retain it for recovery. Local defaults use separate directories on the same machine. Only the credentials are encrypted by the vault. Message caches remain ordinary SQLite files.

Create a short-lived local certificate and start the server in Terminal A. Reuse the certificate until it expires. This command stays in the foreground.

```sh
tls="$HOME/.mailman-keys"
openssl req -x509 -newkey rsa:2048 -nodes -days 7 -subj '/CN=localhost' \
  -addext 'subjectAltName=DNS:localhost,IP:127.0.0.1' \
  -keyout "$tls/local.key" -out "$tls/local.crt"
"$server" serve --cert "$tls/local.crt" --tls-key "$tls/local.key"
```

Sync is manual by default. Add `--sync-seconds 300` to sync accounts with stored credentials at startup and every five minutes after each pass. The minimum interval is 60 seconds. An overlapping write for the same account returns HTTP 409.

## Live checks from Terminal B

From the repository root, issue a disposable token. Each device can read and send from all registered accounts. Only the token digest is persisted. The shell function passes the token through a pipe. Do not paste the token or private mail into a chat.

```sh
server=target/debug/mailman-server
base=https://127.0.0.1:8443/v1/accounts
token=$("$server" device mac-check)
mailman_request() {
  printf 'Authorization: Bearer %s\n' "$token" | curl --silent --show-error \
    --cacert "$HOME/.mailman-keys/local.crt" --header @- --write-out '\nHTTP %{http_code}\n' "$@"
}
mailman_request "$base"
mailman_request "$base/icloud/status"
mailman_request "$base/icloud/folders"
mailman_request "$base/icloud/messages?folder=INBOX&limit=2&offset=0"
mailman_request "$base/icloud/search?q=planetary7429"
mailman_request -X POST "$base/icloud/sync"
```

Use a real folder, UID and validity from a result. Substitute the cursor returned by the earlier status request. Use the returned `next_offset` for a second page.

```sh
mailman_request "$base/icloud/detail?folder=INBOX&uid=7&validity=42"
mailman_request "$base/icloud/changes?after=0&limit=25"
```

Stop Terminal A using Ctrl+C. Restart with the same serve command and retry status and sync in B. Confirm the same device works, the revision advances, and an unchanged sync leaves the cursor unchanged. A new message or flag change should advance the cursor.

**Optional real delivery test.** Replace both addresses with accounts you control. The following command sends one email. Verify the recipient, From address and exactly one Sent copy. SMTP acceptance alone cannot establish delivery. Check the mailbox before retrying any uncertain submission.

```sh
mailman_request -H 'Content-Type: application/json' \
  --data-binary '{"from":"me@icloud.com","to":"recipient@example.org","subject":"MailMan API test","body":"Phase 3 delivery check"}' \
  "$base/icloud/send"
```

Revoke the temporary device. The final request must return HTTP 401. Restart Terminal A and repeat the request before clearing the token to verify revocation survives a restart.

```sh
"$server" revoke mac-check
mailman_request "$base"
```

After the second 401 response, run `unset token` in Terminal B and stop the server with Ctrl+C in Terminal A.

## Endpoint reference

All endpoints require HTTPS and `Authorization: Bearer TOKEN`. GET `/v1/accounts` returns registered IDs and usernames. The routes below are relative to `/v1/accounts/{id}/`. URL-encode query values.

| Route | Input | Result |
| --- | --- | --- |
| GET status | None | Sync revision and latest event cursor |
| GET folders | None | Names, UID validity and counts |
| GET messages | folder, limit, offset | Newest UIDs first, next_offset or null |
| GET detail | folder, uid, validity | Text, sanitized HTML, flags and headers, or 404 for stale identity |
| GET search | q, limit, offset | Ranked matches within this account |
| GET changes | after, limit | Events, cursor and more |
| POST sync | Empty body | Revision and cursor after sync |
| POST send | JSON with from, to, subject and body | SMTP acceptance |

Pages default to 25 entries and allow 1–100. Before an initial listing, read status and keep its cursor. Follow changes from that cursor until `more` is false. Cursors belong to one account. Added, removed and flag events identify a message by folder, validity and UID. Folder events describe creation, removal or a validity reset. Refresh the folder on reset. The event log currently has no pruning. Search and message offsets can shift during sync, so refresh pages when the cursor changes.

This is a local development server. Hosted TLS, off-machine key storage, backup recovery and network access from an iPhone remain untested.
