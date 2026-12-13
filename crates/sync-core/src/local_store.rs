//! SQLite persistence for the disposable Dovecot inbox.

use std::{collections::HashSet, fmt::Write, io, path::Path};

use crate::sqlite::Connection;

pub(crate) struct Message {
    pub uid: u32,
    pub fields: [String; 4],
}

pub(crate) fn read_inbox(path: &Path, uid_validity: u32) -> io::Result<(i64, HashSet<u32>)> {
    let db = Connection::open(path)?;
    db.execute("BEGIN")?;
    let revision = read_revision(&db)?;
    let uids = read_uids(&db, uid_validity)?;
    db.execute("COMMIT")?;
    Ok((revision, uids))
}

pub(crate) fn store_inbox(
    path: &Path,
    uid_validity: u32,
    revision: i64,
    active_uids: &[u32],
    messages: &[Message],
) -> io::Result<()> {
    let db = Connection::open(path)?;
    db.execute("BEGIN IMMEDIATE")?;
    if read_revision(&db)? != revision {
        return Err(io::Error::other(
            "Another sync updated this database. Run sync again.",
        ));
    }

    let existing = read_uids(&db, uid_validity)?;
    let active: HashSet<_> = active_uids.iter().copied().collect();
    let downloaded: HashSet<_> = messages.iter().map(|message| message.uid).collect();
    if messages.len() != downloaded.len() || (&active - &existing) != downloaded {
        return Err(io::Error::other(
            "Downloaded messages do not match the current inbox UID list",
        ));
    }

    db.execute(
        "CREATE TABLE IF NOT EXISTS local_inbox_state (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            revision INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS local_inbox_messages (
            uid_validity INTEGER NOT NULL,
            uid INTEGER NOT NULL,
            subject TEXT NOT NULL,
            sender TEXT NOT NULL,
            sent_date TEXT NOT NULL,
            body TEXT NOT NULL,
            PRIMARY KEY (uid_validity, uid)
        );",
    )?;
    db.execute(&format!(
        "DELETE FROM local_inbox_messages WHERE uid_validity <> {uid_validity}"
    ))?;
    for uid in existing.difference(&active) {
        db.execute(&format!(
            "DELETE FROM local_inbox_messages WHERE uid_validity = {uid_validity} AND uid = {uid}"
        ))?;
    }
    for message in messages {
        let mut insert = format!(
            "INSERT INTO local_inbox_messages VALUES ({uid_validity}, {}",
            message.uid
        );
        for field in &message.fields {
            // Hex literals keep arbitrary MIME text, including quotes and NULs, out of SQL syntax.
            insert.push_str(", CAST(X'");
            for byte in field.as_bytes() {
                write!(insert, "{byte:02x}").expect("writing to String cannot fail");
            }
            insert.push_str("' AS TEXT)");
        }
        insert.push(')');
        db.execute(&insert)?;
    }
    let next_revision = revision
        .checked_add(1)
        .ok_or_else(|| io::Error::other("SQLite sync revision overflow"))?;
    db.execute(&format!(
        "INSERT INTO local_inbox_state VALUES (1, {next_revision})
         ON CONFLICT(id) DO UPDATE SET revision = excluded.revision"
    ))?;
    db.execute("COMMIT")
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

fn read_uids(db: &Connection, uid_validity: u32) -> io::Result<HashSet<u32>> {
    if !table_exists(db, "local_inbox_messages")? {
        return Ok(HashSet::new());
    }
    db.integers(&format!(
        "SELECT uid FROM local_inbox_messages WHERE uid_validity = {uid_validity}"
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
