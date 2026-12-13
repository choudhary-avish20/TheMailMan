//! Incrementally mirror the disposable Dovecot INBOX.

use std::{
    error::Error,
    io::{self, Write},
    net::Ipv4Addr,
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};

use futures_util::TryStreamExt;
use tokio::{net::TcpStream, time::timeout};

use crate::local_store::{self, Message};

type SyncError = Box<dyn Error + Send + Sync>;

struct InboxSnapshot {
    uid_validity: u32,
    revision: i64,
    active_uids: Vec<u32>,
    messages: Vec<(u32, Vec<u8>)>,
}

pub async fn sync_inbox(database: PathBuf) -> Result<(), SyncError> {
    let snapshot = timeout(Duration::from_secs(30), fetch_inbox(database.clone())).await??;
    tokio::task::spawn_blocking(move || {
        let messages = decode_messages(snapshot.messages)?;
        local_store::store_inbox(
            &database,
            snapshot.uid_validity,
            snapshot.revision,
            &snapshot.active_uids,
            &messages,
        )?;
        println!(
            "INBOX: {} stored, {} new",
            snapshot.active_uids.len(),
            messages.len()
        );
        println!("Message bodies fetched: {}", messages.len());
        Ok(())
    })
    .await?
}

async fn fetch_inbox(database: PathBuf) -> Result<InboxSnapshot, SyncError> {
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, 1144)).await?;
    let mut client = async_imap::Client::new(stream);
    client
        .read_response()
        .await?
        .ok_or_else(|| io::Error::other("No greeting from local Dovecot"))?;
    let mut session = client
        .login("fixture", "mailman-local-test")
        .await
        .map_err(|(error, _)| error)?;

    let mailbox = session.examine("INBOX").await?;
    let uid_validity = mailbox
        .uid_validity
        .filter(|value| *value != 0)
        .ok_or_else(|| io::Error::other("INBOX did not report a valid UIDVALIDITY"))?;

    let (revision, stored_uids) =
        tokio::task::spawn_blocking(move || local_store::read_inbox(&database, uid_validity))
            .await??;
    let mut uids: Vec<_> = session.uid_search("ALL").await?.into_iter().collect();
    uids.sort_unstable_by(|left, right| right.cmp(left));

    let mut messages = Vec::new();
    for uid in uids
        .iter()
        .copied()
        .filter(|uid| !stored_uids.contains(uid))
    {
        let mut fetches = std::pin::pin!(
            session
                .uid_fetch(uid.to_string(), "(UID BODY.PEEK[])")
                .await?
        );
        let mut message = None;
        while let Some(fetch) = fetches.try_next().await? {
            if fetch.uid == Some(uid) {
                message = fetch.body().map(<[u8]>::to_vec);
            }
        }
        let message = message.ok_or_else(|| {
            io::Error::other(format!(
                "Message {uid} disappeared during sync. Run sync again."
            ))
        })?;
        messages.push((uid, message));
    }
    session.logout().await?;

    Ok(InboxSnapshot {
        uid_validity,
        revision,
        active_uids: uids,
        messages,
    })
}

fn decode_messages(raw_messages: Vec<(u32, Vec<u8>)>) -> Result<Vec<Message>, SyncError> {
    if raw_messages.is_empty() {
        return Ok(Vec::new());
    }
    let mut child = Command::new("python3")
        .args(["-c", include_str!("decode_mime.py")])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;

    // The decoder reads the complete length-prefixed input before it writes output.
    let write_result = (|| -> io::Result<()> {
        let mut input = child.stdin.take().expect("stdin was configured as piped");
        for (uid, raw) in raw_messages {
            writeln!(input, "{uid} {}", raw.len())?;
            input.write_all(&raw)?;
        }
        input.write_all(b"done\n")
    })();
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!("MIME decoder failed ({})", output.status)).into());
    }
    write_result?;
    String::from_utf8(output.stdout)?
        .lines()
        .map(decode_row)
        .collect()
}

fn decode_row(line: &str) -> Result<Message, SyncError> {
    let mut columns = line.split(':');
    let (Some(uid), Some(subject), Some(sender), Some(sent_date), Some(body), None) = (
        columns.next(),
        columns.next(),
        columns.next(),
        columns.next(),
        columns.next(),
        columns.next(),
    ) else {
        return Err(io::Error::other("Malformed MIME decoder output").into());
    };
    let mut fields = [String::new(), String::new(), String::new(), String::new()];
    for (field, hex) in fields.iter_mut().zip([subject, sender, sent_date, body]) {
        let (pairs, remainder) = hex.as_bytes().as_chunks::<2>();
        if !remainder.is_empty() {
            return Err(io::Error::other("Incomplete MIME decoder field").into());
        }
        let mut bytes = Vec::with_capacity(pairs.len());
        for pair in pairs {
            bytes.push(u8::from_str_radix(std::str::from_utf8(pair)?, 16)?);
        }
        *field = String::from_utf8(bytes)?;
    }
    Ok(Message {
        uid: uid.parse()?,
        fields,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::Connection;
    use std::{collections::HashSet, fs, time::SystemTime};

    #[test]
    fn native_sqlite_keeps_existing_rows_and_applies_incremental_changes() -> Result<(), SyncError>
    {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("mailman-sqlite-{}-{unique}", std::process::id()));
        fs::create_dir(&dir)?;
        let path = dir.join("inbox.sqlite3");

        let result = (|| -> Result<(), SyncError> {
            let (revision, uids) = local_store::read_inbox(&path, 42)?;
            assert_eq!((revision, uids), (0, HashSet::new()));

            let first = decode_messages(vec![(
                1,
                b"Subject: It's a fixture\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\nCaf=C3=A9=00\r\n".to_vec(),
            )])?;
            local_store::store_inbox(&path, 42, 0, &[1], &first)?;

            // Databases from before revision tracking have message rows but no state table.
            let db = Connection::open(&path)?;
            db.execute("DROP TABLE local_inbox_state")?;
            assert_eq!(local_store::read_inbox(&path, 42)?, (0, HashSet::from([1])));

            let second = decode_messages(vec![(
                2,
                b"Subject: A second fixture\r\n\r\nHello".to_vec(),
            )])?;
            local_store::store_inbox(&path, 42, 0, &[1, 2], &second)?;
            assert_eq!(db.integers("SELECT COUNT(*) FROM local_inbox_messages WHERE uid = 1 AND hex(body) = '436166C3A9000D0A'")?, vec![1]);
            assert!(local_store::store_inbox(&path, 42, 0, &[2], &[]).is_err());
            assert!(local_store::store_inbox(&path, 43, 1, &[1, 2], &second).is_err());
            assert_eq!(
                local_store::read_inbox(&path, 42)?,
                (1, HashSet::from([1, 2]))
            );

            local_store::store_inbox(&path, 42, 1, &[2], &[])?;
            assert_eq!(local_store::read_inbox(&path, 42)?, (2, HashSet::from([2])));
            local_store::store_inbox(&path, 43, 2, &[1], &first)?;
            assert_eq!(local_store::read_inbox(&path, 42)?, (3, HashSet::new()));
            assert_eq!(local_store::read_inbox(&path, 43)?, (3, HashSet::from([1])));
            Ok(())
        })();

        let cleanup = fs::remove_dir_all(dir);
        result?;
        cleanup?;
        Ok(())
    }
}
