//! First Phase 1 milestone: mirror the disposable Dovecot INBOX.

use std::{
    error::Error,
    io::{self, Write},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use futures_util::TryStreamExt;
use tokio::{net::TcpStream, time::timeout};

type SyncError = Box<dyn Error + Send + Sync>;

struct InboxSnapshot {
    uid_validity: u32,
    messages: Vec<(u32, Vec<u8>)>,
}

pub async fn sync_inbox(database: PathBuf) -> Result<(), SyncError> {
    let snapshot = timeout(Duration::from_secs(30), fetch_inbox()).await??;
    tokio::task::spawn_blocking(move || store_inbox(&database, snapshot)).await?
}

async fn fetch_inbox() -> Result<InboxSnapshot, SyncError> {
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

    let mut uids: Vec<_> = session.uid_search("ALL").await?.into_iter().collect();
    uids.sort_unstable_by(|left, right| right.cmp(left));

    let mut messages = Vec::with_capacity(uids.len());
    for uid in uids {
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
        messages,
    })
}

fn store_inbox(database: &Path, snapshot: InboxSnapshot) -> Result<(), SyncError> {
    let mut child = Command::new("python3")
        .args(["-c", include_str!("local_store.py")])
        .arg(database)
        .arg(snapshot.uid_validity.to_string())
        .stdin(Stdio::piped())
        .spawn()?;

    // Length-prefixed records preserve raw MIME bytes, including newlines.
    let write_result = (|| -> io::Result<()> {
        let mut input = child.stdin.take().expect("stdin was configured as piped");
        for (uid, message) in snapshot.messages {
            writeln!(input, "{uid} {}", message.len())?;
            input.write_all(&message)?;
        }
        input.write_all(b"done\n")
    })();
    let status = child.wait()?;
    if !status.success() {
        return Err(io::Error::other(format!("Local SQLite import failed ({status})")).into());
    }
    write_result?;
    Ok(())
}
