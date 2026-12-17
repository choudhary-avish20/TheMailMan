//! SQLite persistence for the disposable Dovecot inbox.

use std::{
    collections::{BTreeMap, HashSet},
    fmt::Write,
    fs::OpenOptions,
    io,
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

use crate::{
    account::{Account, servers},
    sqlite::Connection,
};

pub(crate) struct Message {
    pub uid: u32,
    pub fields: [String; 5],
}

pub(crate) struct FolderSnapshot<T> {
    pub name: String,
    pub uid_validity: u32,
    pub flags_by_uid: BTreeMap<u32, String>,
    pub messages: T,
}

pub fn add_account(path: &Path, provider: &str, username: &str) -> io::Result<()> {
    if servers(provider).is_none()
        || username.trim() != username
        || username.is_empty()
        || username.contains(char::is_control)
    {
        return Err(io::Error::other(
            "Supply a supported provider, valid hosts and an IMAP username",
        ));
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    let db = Connection::open(path)?;
    db.execute("BEGIN IMMEDIATE")?;
    create_account_table(&db)?;
    db.execute(&format!(
        "INSERT INTO local_account VALUES (1, {}, {})",
        sqlite_text(provider),
        sqlite_text(username)
    ))?;
    db.execute("COMMIT")
}

fn create_account_table(db: &Connection) -> io::Result<()> {
    db.execute(
        "CREATE TABLE IF NOT EXISTS local_account (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        provider TEXT NOT NULL,
        username TEXT NOT NULL
    )",
    )
}

pub(crate) fn open_mailbox(path: &Path) -> io::Result<(i64, Account)> {
    let db = Connection::open(path)?;
    db.execute("BEGIN IMMEDIATE")?;
    db.execute(
        "CREATE TABLE IF NOT EXISTS local_inbox_state (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            revision INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS local_folders (
            name TEXT PRIMARY KEY NOT NULL,
            uid_validity INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS local_messages (
            folder TEXT NOT NULL,
            uid_validity INTEGER NOT NULL,
            uid INTEGER NOT NULL,
            subject TEXT NOT NULL,
            sender TEXT NOT NULL,
            sent_date TEXT NOT NULL,
            body TEXT NOT NULL,
            flags TEXT NOT NULL DEFAULT '',
            PRIMARY KEY (folder, uid_validity, uid)
        );",
    )?;
    if table_exists(&db, "local_inbox_messages")? {
        let flags = if db
            .integers(
                "SELECT 1 FROM pragma_table_info('local_inbox_messages') WHERE name = 'flags'",
            )?
            .is_empty()
        {
            "''"
        } else {
            "flags"
        };
        db.execute(&format!(
            "INSERT INTO local_messages (folder, uid_validity, uid, subject, sender, sent_date, body, flags)
             SELECT 'INBOX', uid_validity, uid, subject, sender, sent_date, body, {flags}
             FROM local_inbox_messages;
             DROP TABLE local_inbox_messages;"
        ))?;
    }
    if db
        .integers("SELECT 1 FROM pragma_table_info('local_messages') WHERE name = 'body_html'")?
        .is_empty()
    {
        db.execute("ALTER TABLE local_messages ADD COLUMN body_html TEXT")?;
    }
    db.execute(
        "CREATE VIEW IF NOT EXISTS local_inbox_messages AS
         SELECT uid_validity, uid, subject, sender, sent_date, body, flags
         FROM local_messages WHERE folder = 'INBOX'",
    )?;
    create_account_table(&db)?;
    db.execute("INSERT OR IGNORE INTO local_account VALUES (1, 'fixture', 'fixture')")?;
    let account = read_account(&db)?;

    if !table_exists(&db, "local_search")? {
        db.execute(
            "CREATE VIRTUAL TABLE local_search USING fts5(subject, sender, body);
             INSERT INTO local_search(rowid, subject, sender, body)
                 SELECT rowid, subject, sender, body FROM local_messages;
             CREATE TRIGGER local_search_insert AFTER INSERT ON local_messages BEGIN
                 INSERT INTO local_search(rowid, subject, sender, body)
                 VALUES (new.rowid, new.subject, new.sender, new.body);
             END;
             CREATE TRIGGER local_search_delete AFTER DELETE ON local_messages BEGIN
                 DELETE FROM local_search WHERE rowid = old.rowid;
             END;",
        )?;
    }
    db.execute(include_str!("changes.sql"))?;
    let revision = read_revision(&db)?;
    db.execute("COMMIT")?;
    Ok((revision, account))
}

#[cfg(target_os = "macos")]
pub fn forget_password(path: &Path) -> io::Result<()> {
    let account = read_account(&existing_database(path)?)?;
    crate::keychain::Keychain::new(&account.provider, &account.username)?.forget()
}

pub(crate) fn registered(path: &Path) -> io::Result<Account> {
    read_account(&existing_database(path)?)
}

pub(crate) fn message_validity(path: &Path, folder: &str, uid: u32) -> io::Result<u32> {
    let rows = existing_database(path)?.integers(&format!(
        "SELECT uid_validity FROM local_messages WHERE folder={} AND uid={uid}",
        sqlite_text(folder)
    ))?;
    match rows.as_slice() {
        [value] => u32::try_from(*value).map_err(io::Error::other),
        _ => Err(io::Error::other(
            "Message not found. Sync before fetching attachments.",
        )),
    }
}

fn read_account(db: &Connection) -> io::Result<Account> {
    let mut profiles = db.rows("SELECT provider, username FROM local_account WHERE id = 1")?;
    let profile = profiles
        .pop()
        .ok_or_else(|| io::Error::other("Missing account profile"))?;
    let [provider, username] = profile
        .try_into()
        .map_err(|_| io::Error::other("Invalid account profile"))?;

    Ok(Account { provider, username })
}

pub(crate) fn stored_uids(
    path: &Path,
    folder: &str,
    uid_validity: u32,
) -> io::Result<HashSet<u32>> {
    read_uids(&Connection::open(path)?, &sqlite_text(folder), uid_validity)
}

pub(crate) fn store_mailbox(
    path: &Path,
    revision: i64,
    folders: &[FolderSnapshot<Vec<Message>>],
) -> io::Result<()> {
    if !folders.iter().any(|folder| folder.name == "INBOX") {
        return Err(io::Error::other(
            "The server did not list a selectable INBOX",
        ));
    }
    let db = Connection::open(path)?;
    db.execute("BEGIN IMMEDIATE")?;
    if read_revision(&db)? != revision {
        return Err(io::Error::other(
            "Another sync updated this database. Run sync again.",
        ));
    }

    for folder in folders {
        store_folder(&db, folder)?;
    }
    let names = folders
        .iter()
        .map(|folder| sqlite_text(&folder.name))
        .collect::<Vec<_>>()
        .join(",");
    db.execute(&format!(
        "DELETE FROM local_messages WHERE folder NOT IN ({names});
         DELETE FROM local_folders WHERE name NOT IN ({names});"
    ))?;

    let next_revision = revision
        .checked_add(1)
        .ok_or_else(|| io::Error::other("SQLite sync revision overflow"))?;
    db.execute(&format!(
        "INSERT INTO local_inbox_state VALUES (1, {next_revision})
         ON CONFLICT(id) DO UPDATE SET revision = excluded.revision"
    ))?;
    db.execute("COMMIT")
}

fn store_folder(db: &Connection, snapshot: &FolderSnapshot<Vec<Message>>) -> io::Result<()> {
    let folder = sqlite_text(&snapshot.name);
    let uid_validity = snapshot.uid_validity;
    let flags_by_uid = &snapshot.flags_by_uid;
    let messages = &snapshot.messages;
    let existing = read_uids(db, &folder, uid_validity)?;
    let active: HashSet<_> = flags_by_uid.keys().copied().collect();
    let downloaded: HashSet<_> = messages.iter().map(|message| message.uid).collect();
    if messages.len() != downloaded.len() || (&active - &existing) != downloaded {
        return Err(io::Error::other(format!(
            "Downloaded messages do not match the UID list for {}",
            snapshot.name
        )));
    }

    db.execute(&format!(
        "INSERT INTO local_folders VALUES ({folder}, {uid_validity})
         ON CONFLICT(name) DO UPDATE SET uid_validity = excluded.uid_validity;
         DELETE FROM local_messages WHERE folder = {folder} AND (uid_validity <> {uid_validity} OR body_html IS NULL)"
    ))?;
    for uid in existing.difference(&active) {
        db.execute(&format!(
            "DELETE FROM local_messages WHERE folder = {folder} AND uid_validity = {uid_validity} AND uid = {uid}"
        ))?;
    }
    for message in messages {
        let [subject, sender, sent_date, body, html] =
            message.fields.each_ref().map(|field| sqlite_text(field));
        let flags = sqlite_text(&flags_by_uid[&message.uid]);
        db.execute(&format!(
            "INSERT INTO local_messages
                (folder, uid_validity, uid, subject, sender, sent_date, body, flags, body_html)
             VALUES ({folder}, {uid_validity}, {}, {subject}, {sender}, {sent_date}, {body}, {flags}, {html})",
            message.uid,
        ))?;
    }
    for uid in existing.intersection(&active) {
        let flags = sqlite_text(&flags_by_uid[uid]);
        db.execute(&format!(
            "UPDATE local_messages SET flags = {flags}
             WHERE folder = {folder} AND uid_validity = {uid_validity} AND uid = {uid} AND flags <> {flags}"
        ))?;
    }
    Ok(())
}

fn read_revision(db: &Connection) -> io::Result<i64> {
    if !table_exists(db, "local_inbox_state")? {
        return Ok(0);
    }
    Ok(db
        .integers("SELECT revision FROM local_inbox_state WHERE id = 1")?
        .first()
        .copied()
        .unwrap_or(0))
}

fn read_uids(db: &Connection, folder: &str, uid_validity: u32) -> io::Result<HashSet<u32>> {
    db.integers(&format!(
        "SELECT uid FROM local_messages WHERE folder = {folder} AND uid_validity = {uid_validity} AND body_html IS NOT NULL"
    ))?
    .into_iter()
    .map(|uid| u32::try_from(uid).map_err(io::Error::other))
    .collect()
}

fn table_exists(db: &Connection, name: &str) -> io::Result<bool> {
    // The only callers supply fixed table names from this module.
    Ok(!db
        .integers(&format!(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '{name}'"
        ))?
        .is_empty())
}

fn sqlite_text(value: &str) -> String {
    // Hex literals keep arbitrary message text, including quotes and NULs, out of SQL syntax.
    let mut literal = String::from("CAST(X'");
    for byte in value.as_bytes() {
        write!(literal, "{byte:02x}").expect("writing to String cannot fail");
    }
    literal.push_str("' AS TEXT)");
    literal
}

fn existing_database(path: &Path) -> io::Result<Connection> {
    if !path.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Sync the mailbox first",
        ));
    }
    Connection::open(path)
}

pub fn list_folders(path: &Path) -> io::Result<Vec<Vec<String>>> {
    existing_database(path)?.rows(
        "SELECT name, COUNT(m.uid) FROM local_folders f
         LEFT JOIN local_messages m ON m.folder = f.name
         GROUP BY f.name ORDER BY f.name",
    )
}

pub fn list_messages(path: &Path, folder: &str) -> io::Result<Vec<Vec<String>>> {
    let folder = sqlite_text(folder);
    let db = existing_database(path)?;
    if db
        .integers(&format!(
            "SELECT 1 FROM local_folders WHERE name = {folder}"
        ))?
        .is_empty()
    {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Folder is absent from the local mailbox",
        ));
    }
    db.rows(&format!(
        "SELECT uid, sent_date, sender, subject, flags FROM local_messages
         WHERE folder = {folder} ORDER BY uid DESC"
    ))
}

/// Search all folders in one synced account, requiring every term to match.
pub fn search_messages(path: &Path, query: &str) -> io::Result<Vec<Vec<String>>> {
    let expression = search_expression(query)?;
    let db = existing_database(path)?;
    if !table_exists(&db, "local_search")? {
        return Err(io::Error::other(
            "Run sync on this database to create its search index",
        ));
    }

    db.rows(&format!(
        "SELECT m.folder, m.uid, m.sent_date, m.sender, m.subject, m.flags
         FROM local_search JOIN local_messages AS m ON m.rowid = local_search.rowid
         WHERE local_search MATCH {expression}
         ORDER BY local_search.rank, m.folder, m.uid DESC"
    ))
}

pub fn show_html(path: &Path, folder: &str, uid: u32) -> io::Result<String> {
    let db = existing_database(path)?;
    let folder = sqlite_text(folder);
    if db
        .integers("SELECT 1 FROM pragma_table_info('local_messages') WHERE name = 'body_html'")?
        .is_empty()
    {
        return Err(io::Error::other("Run sync to populate HTML for older mail"));
    }
    let rows = db.rows(&format!(
        "SELECT hex(body_html) FROM local_messages
         WHERE folder = {folder} AND uid = {uid} AND body_html IS NOT NULL"
    ))?;
    let html = rows.first().and_then(|row| row.first()).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "No cached HTML for this message. Check the UID and run sync.",
        )
    })?;
    decode_hex(html)
}

pub fn show_message(path: &Path, folder: &str, uid: u32) -> io::Result<Vec<String>> {
    let folder = sqlite_text(folder);
    existing_database(path)?
        .rows(&format!(
            "SELECT subject, sender, sent_date, flags, hex(body) FROM local_messages
             WHERE folder = {folder} AND uid = {uid}"
        ))?
        .pop()
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Message is absent from the local folder",
            )
        })
        .and_then(|mut row| {
            let body = row
                .pop()
                .ok_or_else(|| io::Error::other("Missing message body"))?;
            row.push(decode_hex(&body)?);
            Ok(row)
        })
}

pub(crate) fn decode_hex(hex: &str) -> io::Result<String> {
    let (pairs, remainder) = hex.as_bytes().as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(io::Error::other("Incomplete encoded text field"));
    }
    let mut bytes = Vec::with_capacity(pairs.len());
    for pair in pairs {
        let pair = std::str::from_utf8(pair).map_err(io::Error::other)?;
        bytes.push(u8::from_str_radix(pair, 16).map_err(io::Error::other)?);
    }
    String::from_utf8(bytes).map_err(io::Error::other)
}

fn search_expression(query: &str) -> io::Result<String> {
    // Quote each term for FTS5 so punctuation and words like OR are treated as text.
    let terms = query
        .split_whitespace()
        .filter(|term| term.chars().any(char::is_alphanumeric))
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect::<Vec<_>>();
    if terms.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Enter a word or number to search for",
        ));
    }
    Ok(sqlite_text(&terms.join(" AND ")))
}

pub mod api;
