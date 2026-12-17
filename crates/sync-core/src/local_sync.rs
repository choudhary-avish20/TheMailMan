//! Incrementally mirror folders from an IMAP account.

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    io::{self, Write},
    net::Ipv4Addr,
    path::PathBuf,
    process::{Command, Stdio},
    time::Duration,
};

use async_imap::{
    Session,
    types::{Flag, NameAttribute},
};
use futures_util::TryStreamExt;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    time::timeout,
};

use crate::{
    account::{Account, TlsProcess, prompt_password, servers},
    local_store::{self, FolderSnapshot, Message},
};

pub(crate) type SyncError = Box<dyn Error + Send + Sync>;

type RawFolder = FolderSnapshot<Vec<(u32, Vec<u8>)>>;

// Only a confirmed missing item permits a write after successful authentication.
fn resolve_password(
    saved: io::Result<Option<String>>,
    prompt: impl FnOnce() -> io::Result<String>,
) -> io::Result<(String, bool)> {
    match saved {
        Ok(Some(password)) => Ok((password, false)),
        Ok(None) => Ok((prompt()?, true)),
        Err(error) => {
            eprintln!("{error}. Using a one-time prompt without saving.");
            Ok((prompt()?, false))
        }
    }
}

pub(crate) async fn credentials(account: Account) -> Result<(Account, String, bool), SyncError> {
    servers(&account.provider).ok_or_else(|| io::Error::other("Unsupported remote account"))?;
    tokio::task::spawn_blocking(move || {
        #[cfg(target_os = "macos")]
        let saved = crate::keychain::Keychain::new(&account.provider, &account.username)?.read();
        #[cfg(not(target_os = "macos"))]
        let saved = Ok(None);
        let (password, save) = resolve_password(saved, prompt_password)?;
        Ok((account, password, save))
    })
    .await?
}

pub(crate) async fn remember(
    account: Account,
    password: String,
    save: bool,
) -> Result<(), SyncError> {
    #[cfg(not(target_os = "macos"))]
    let _ = (account, password, save);
    #[cfg(target_os = "macos")]
    if save {
        let result = tokio::task::spawn_blocking(move || {
            crate::keychain::Keychain::new(&account.provider, &account.username)?.save(&password)
        })
        .await?;
        match result {
            Ok(()) => eprintln!("App password saved in macOS Keychain."),
            Err(error) => eprintln!("Could not save app password: {error}."),
        }
    }
    Ok(())
}

pub async fn sync_mailbox(database: PathBuf) -> Result<(), SyncError> {
    sync_with(database, None).await
}

pub async fn sync_with(
    database: PathBuf,
    login: Option<crate::ServerLogin>,
) -> Result<(), SyncError> {
    let path = database.clone();
    let (revision, account) =
        tokio::task::spawn_blocking(move || local_store::open_mailbox(&path)).await??;
    if let Some(ref auth) = login {
        auth.check(&account)?;
    }
    let raw_folders = if account.provider == "fixture" {
        timeout(Duration::from_secs(30), async {
            let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, 1144)).await?;
            fetch_mailbox(
                stream,
                database.clone(),
                &account.username,
                "mailman-local-test",
            )
            .await
        })
        .await??
    } else {
        let (account, password, needs_save) = match login {
            Some(auth) => (account, auth.password, false),
            None => credentials(account).await?,
        };
        let host = servers(&account.provider).unwrap().imap;
        let (_tls, stream) = TlsProcess::connect(host, 993)?;
        let folders = timeout(
            Duration::from_secs(900),
            fetch_mailbox(stream, database.clone(), &account.username, &password),
        )
        .await??;
        remember(account, password, needs_save).await?;
        folders
    };
    tokio::task::spawn_blocking(move || {
        let mut folders = Vec::with_capacity(raw_folders.len());
        for folder in raw_folders {
            folders.push(FolderSnapshot {
                name: folder.name,
                uid_validity: folder.uid_validity,
                flags_by_uid: folder.flags_by_uid,
                messages: decode_messages(folder.messages)?,
            });
        }
        local_store::store_mailbox(&database, revision, &folders)?;
        let mut fetched = 0;
        for folder in folders {
            println!(
                "{}: {} stored, {} new",
                folder.name,
                folder.flags_by_uid.len(),
                folder.messages.len()
            );
            fetched += folder.messages.len();
        }
        println!("Message bodies fetched: {fetched}");
        Ok(())
    })
    .await?
}

async fn login<T: AsyncRead + AsyncWrite + Unpin + std::fmt::Debug + Send>(
    stream: T,
    username: &str,
    password: &str,
) -> Result<Session<T>, SyncError> {
    let mut client = async_imap::Client::new(stream);
    timeout(Duration::from_secs(15), client.read_response())
        .await??
        .ok_or_else(|| io::Error::other("No greeting from the IMAP server"))?;
    let session = client.login(username, password).await.map_err(|_| {
        io::Error::other("IMAP login failed. Check the username and app-specific password. On macOS, use forget-password <database-path> to clear a saved password.")
    })?;

    Ok(session)
}

pub async fn attachments(
    database: PathBuf,
    folder: &str,
    uid: u32,
    download: Option<(&str, &std::path::Path)>,
) -> Result<(), SyncError> {
    let validity = local_store::message_validity(&database, folder, uid)?;
    let account = local_store::registered(&database)?;
    let (account, password, save) = if account.provider == "fixture" {
        (account, "mailman-local-test".to_string(), false)
    } else {
        credentials(account).await?
    };
    timeout(Duration::from_secs(300), async {
        if account.provider == "fixture" {
            let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, 1144)).await?;
            let mut session = login(stream, &account.username, &password).await?;
            crate::parts::attachments(&mut session, folder, validity, uid, download).await?;
            session.logout().await?;
        } else {
            let (_tls, stream) =
                TlsProcess::connect(servers(&account.provider).unwrap().imap, 993)?;
            let mut session = login(stream, &account.username, &password).await?;
            crate::parts::attachments(&mut session, folder, validity, uid, download).await?;
            session.logout().await?;
        }
        Ok::<_, SyncError>(())
    })
    .await??;
    remember(account, password, save).await
}

async fn fetch_mailbox<T>(
    stream: T,
    database: PathBuf,
    username: &str,
    password: &str,
) -> Result<Vec<RawFolder>, SyncError>
where
    T: AsyncRead + AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let mut session = login(stream, username, password).await?;
    let mut names = BTreeSet::new();
    {
        let mut folders = std::pin::pin!(session.list(Some(""), Some("*")).await?);
        while let Some(folder) = folders.try_next().await? {
            if !folder.attributes().contains(&NameAttribute::NoSelect) {
                let name = folder.name();
                names.insert(if name.eq_ignore_ascii_case("INBOX") {
                    "INBOX".to_owned()
                } else {
                    name.to_owned()
                });
            }
        }
    }
    if !names.contains("INBOX") {
        return Err(io::Error::other("The server did not list a selectable INBOX").into());
    }
    let mut folders = Vec::with_capacity(names.len());
    for name in names {
        folders.push(fetch_folder(&mut session, database.clone(), name).await?);
    }
    session.logout().await?;
    Ok(folders)
}

async fn fetch_folder<T>(
    session: &mut Session<T>,
    database: PathBuf,
    name: String,
) -> Result<RawFolder, SyncError>
where
    T: AsyncRead + AsyncWrite + Unpin + std::fmt::Debug + Send,
{
    let mailbox = session.examine(&name).await?;
    let uid_validity = mailbox
        .uid_validity
        .filter(|value| *value != 0)
        .ok_or_else(|| io::Error::other(format!("{name} did not report a valid UIDVALIDITY")))?;

    let folder = name.clone();
    let stored_uids = tokio::task::spawn_blocking(move || {
        local_store::stored_uids(&database, &folder, uid_validity)
    })
    .await??;
    let uids = session.uid_search("ALL").await?;
    let mut flags_by_uid = BTreeMap::new();
    if !uids.is_empty() {
        let mut fetches = std::pin::pin!(session.uid_fetch("1:*", "(UID FLAGS)").await?);
        while let Some(fetch) = fetches.try_next().await? {
            if let Some(uid) = fetch.uid.filter(|uid| uids.contains(uid)) {
                flags_by_uid.insert(uid, persistent_flags(fetch.flags()));
            }
        }
        if flags_by_uid.len() != uids.len() {
            return Err(io::Error::other(format!(
                "{name} changed while fetching flags. Run sync again."
            ))
            .into());
        }
    }

    let mut messages = Vec::new();
    for uid in flags_by_uid
        .keys()
        .rev()
        .copied()
        .filter(|uid| !stored_uids.contains(uid))
    {
        let message = crate::parts::readable(session, uid).await?;
        messages.push((uid, message));
    }
    Ok(FolderSnapshot {
        name,
        uid_validity,
        flags_by_uid,
        messages,
    })
}

fn persistent_flags<'a>(flags: impl Iterator<Item = Flag<'a>>) -> String {
    let mut flags: Vec<_> = flags
        .filter_map(|flag| match flag {
            Flag::Seen => Some("\\Seen".to_owned()),
            Flag::Answered => Some("\\Answered".to_owned()),
            Flag::Flagged => Some("\\Flagged".to_owned()),
            Flag::Deleted => Some("\\Deleted".to_owned()),
            Flag::Draft => Some("\\Draft".to_owned()),
            Flag::Recent | Flag::MayCreate => None,
            Flag::Custom(name) => Some(name.into_owned()),
        })
        .collect();
    flags.sort_unstable();
    flags.dedup();
    flags.join(" ")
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
    let columns: Vec<_> = line.split(':').collect();
    let [uid, subject, sender, sent_date, body, html] = columns.as_slice() else {
        return Err(io::Error::other("Malformed MIME decoder output").into());
    };
    let fields = [
        local_store::decode_hex(subject)?,
        local_store::decode_hex(sender)?,
        local_store::decode_hex(sent_date)?,
        local_store::decode_hex(body)?,
        local_store::decode_hex(html)?,
    ];
    Ok(Message {
        uid: uid.parse()?,
        fields,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::Connection;
    use std::{fs, time::SystemTime};

    #[test]
    fn credential_lookup_controls_prompt_and_save() {
        let prompt = || Ok("entered".to_owned());
        assert_eq!(
            resolve_password(Ok(Some("stored".into())), || panic!("unexpected prompt")).unwrap(),
            ("stored".into(), false)
        );
        assert_eq!(
            resolve_password(Ok(None), prompt).unwrap(),
            ("entered".into(), true)
        );
        assert_eq!(
            resolve_password(Err(io::Error::other("unavailable")), prompt).unwrap(),
            ("entered".into(), false)
        );
        assert!(resolve_password(Ok(None), || Err(io::Error::other("cancelled"))).is_err());
    }

    #[test]
    fn decodes_alternatives_and_removes_active_content() -> Result<(), SyncError> {
        let multipart = concat!(
            "Content-Type: multipart/alternative; boundary=part\r\n\r\n",
            "--part\r\nContent-Type: text/plain; charset=iso-8859-1\r\n",
            "Content-Transfer-Encoding: quoted-printable\r\n\r\nCaf=E9\r\n",
            "--part\r\nContent-Type: text/html\r\n\r\n",
            "<p onclick='attack()'>Hello <strong>world</strong></p>",
            "<img src='https://example.com/pixel'><script>attack()</script>",
            "<a href='javascript:attack()'>Details</a>\r\n--part--\r\n"
        );
        let html = concat!(
            "Content-Type: text/html; charset=utf-8\r\n\r\n",
            "<style>danger</style><p>Lunch &amp; tea</p><p>Next week</p>"
        );
        let messages = decode_messages(vec![
            (1, multipart.as_bytes().to_vec()),
            (2, html.as_bytes().to_vec()),
            (3, b"Content-Type: text/plain\r\n\r\n<test> & tea".to_vec()),
        ])?;
        assert_eq!(messages[0].fields[3], "Café");
        assert_eq!(
            messages[0].fields[4],
            "<p>Hello <strong>world</strong></p>Details"
        );
        assert_eq!(messages[1].fields[3], "Lunch & tea\nNext week");
        assert_eq!(
            messages[1].fields[4],
            "<p>Lunch &amp; tea</p><p>Next week</p>"
        );
        assert_eq!(messages[2].fields[4], "<pre>&lt;test&gt; &amp; tea</pre>");
        Ok(())
    }

    #[test]
    fn searches_visible_html_across_folder_moves_and_isolates_accounts() -> Result<(), SyncError> {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("mailman-search-{}-{unique}", std::process::id()));
        fs::create_dir(&dir)?;
        let result = (|| -> Result<(), SyncError> {
            let raw = concat!(
                "Subject: Agenda\r\nFrom: alex@example.org\r\n",
                "Content-Type: text/html; charset=windows-1252\r\n",
                "Content-Transfer-Encoding: quoted-printable\r\n\r\n",
                "<p>Caf=E9 <b>reservation</b></p><iframe src='https://tracker.invalid'>hiddenword</iframe>"
            );
            let snapshot = |folder: &str,
                            uid: u32,
                            source: &str|
             -> Result<FolderSnapshot<Vec<Message>>, SyncError> {
                Ok(FolderSnapshot {
                    name: folder.into(),
                    uid_validity: 10,
                    flags_by_uid: BTreeMap::from([(uid, String::new())]),
                    messages: decode_messages(vec![(uid, source.as_bytes().to_vec())])?,
                })
            };
            let first = dir.join("first.db");
            let second = dir.join("second.db");
            for (path, source) in [(&first, raw), (&second, "Subject: Other\r\n\r\nOther body")] {
                let revision = local_store::open_mailbox(path)?.0;
                local_store::store_mailbox(path, revision, &[snapshot("INBOX", 7, source)?])?;
            }
            assert_eq!(
                local_store::show_html(&first, "INBOX", 7)?,
                "<p>Café <b>reservation</b></p>"
            );
            assert_eq!(
                local_store::show_message(&first, "INBOX", 7)?[4],
                "Café reservation"
            );
            for term in [
                "Agenda",
                "alex@example.org",
                "Café reservation",
                "agenda alex reservation",
            ] {
                let hits = local_store::search_messages(&first, term)?;
                assert_eq!(hits.len(), 1);
                assert_eq!(&hits[0][..2], ["INBOX", "7"]);
                assert!(local_store::search_messages(&second, term)?.is_empty());
            }
            for term in ["tracker", "hiddenword", "agenda missing"] {
                assert!(local_store::search_messages(&first, term)?.is_empty());
            }
            let revision = local_store::open_mailbox(&first)?.0;
            let empty = FolderSnapshot {
                name: "INBOX".into(),
                uid_validity: 10,
                flags_by_uid: BTreeMap::new(),
                messages: Vec::new(),
            };
            local_store::store_mailbox(&first, revision, &[empty, snapshot("Archive", 12, raw)?])?;
            let hits = local_store::search_messages(&first, "reservation")?;
            assert_eq!(hits.len(), 1);
            assert_eq!(&hits[0][..2], ["Archive", "12"]);
            Ok(())
        })();
        let cleanup = fs::remove_dir_all(dir);
        result?;
        cleanup?;
        Ok(())
    }

    #[test]
    fn folder_sync_migrates_inbox_and_saves_folder_changes_atomically() -> Result<(), SyncError> {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("mailman-folder-{}-{unique}", std::process::id()));
        fs::create_dir(&dir)?;
        let path = dir.join("mail.sqlite3");

        let result = (|| -> Result<(), SyncError> {
            let db = Connection::open(&path)?;
            db.execute(
                "CREATE TABLE local_inbox_messages (
                    uid_validity INTEGER, uid INTEGER, subject TEXT, sender TEXT, sent_date TEXT, body TEXT,
                    PRIMARY KEY (uid_validity, uid)
                 );
                 INSERT INTO local_inbox_messages VALUES (42, 1, 'Legacy', '', '', 'Original body')",
            )?;
            assert_eq!(local_store::open_mailbox(&path)?.0, 0);
            // Legacy rows stay readable until a successful sync refreshes their HTML.
            assert!(local_store::stored_uids(&path, "INBOX", 42)?.is_empty());
            assert_eq!(
                local_store::show_message(&path, "INBOX", 1)?[4],
                "Original body"
            );
            assert!(local_store::stored_uids(&path, "Archive", 42)?.is_empty());

            let inbox = FolderSnapshot {
                name: "INBOX".into(),
                uid_validity: 42,
                flags_by_uid: BTreeMap::new(),
                messages: Vec::new(),
            };
            let archive = FolderSnapshot {
                name: "Archive".into(),
                uid_validity: 42,
                flags_by_uid: BTreeMap::from([(1, "\\Seen".into())]),
                messages: Vec::new(),
            };

            assert!(local_store::store_mailbox(&path, 0, &[inbox, archive]).is_err());
            assert_eq!(
                db.integers("SELECT COUNT(*) FROM local_inbox_messages")?,
                vec![1]
            );

            let inbox = FolderSnapshot {
                name: "INBOX".into(),
                uid_validity: 42,
                flags_by_uid: BTreeMap::new(),
                messages: Vec::new(),
            };
            let archive = FolderSnapshot {
                name: "Archive".into(),
                uid_validity: 42,
                flags_by_uid: BTreeMap::from([(1, "\\Seen".into())]),
                messages: decode_messages(vec![(
                    1,
                    b"Subject: Legacy\r\n\r\nOriginal body".to_vec(),
                )])?,
            };
            local_store::store_mailbox(&path, 0, &[inbox, archive])?;
            assert_eq!(
                db.integers("SELECT COUNT(*) FROM local_inbox_messages")?,
                vec![0]
            );
            assert_eq!(db.integers("SELECT COUNT(*) FROM local_messages WHERE folder = 'Archive' AND uid = 1 AND subject = 'Legacy' AND body = 'Original body' AND flags = '\\Seen'")?, vec![1]);
            assert_eq!(db.integers("SELECT COUNT(*) FROM local_folders")?, vec![2]);
            assert_eq!(
                local_store::show_html(&path, "Archive", 1)?,
                "<pre>Original body</pre>"
            );
            assert!(local_store::stored_uids(&path, "Archive", 42)?.contains(&1));
            let hits = local_store::search_messages(&path, "legacy original")?;
            assert_eq!(hits.len(), 1);
            assert_eq!(&hits[0][..2], ["Archive", "1"]);
            assert!(local_store::search_messages(&path, "legacy missing")?.is_empty());
            Ok(())
        })();

        let cleanup = fs::remove_dir_all(dir);
        result?;
        cleanup?;
        Ok(())
    }
}

#[cfg(test)]
mod wire_tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        os::unix::net::UnixStream as Socket,
    };
    use tokio::net::UnixStream;

    // A scripted peer checks actual async-imap requests. No listener or account is needed.
    #[test]
    fn selective_sync_and_explicit_attachment() -> Result<(), SyncError> {
        let (client, mut peer) = Socket::pair()?;
        client.set_nonblocking(true)?;
        peer.set_read_timeout(Some(Duration::from_secs(5)))?;
        let server = std::thread::spawn(move || {
            let mut input = BufReader::new(peer.try_clone().unwrap());
            let header = "Subject: Notes\r\nFrom: test@example.org\r\n\r\n";
            let structure = r#"((("TEXT" "PLAIN" ("CHARSET" "utf-8") NIL NIL "QUOTED-PRINTABLE" 9 1)("TEXT" "HTML" NIL NIL NIL "7BIT" 9 1) "ALTERNATIVE")("APPLICATION" "OCTET-STREAM" ("NAME" "file.bin") NIL NIL "BASE64" 4 NIL ("ATTACHMENT" ("FILENAME" "file.bin")))("TEXT" "PLAIN" NIL NIL NIL "7BIT" 50 1 NIL ("ATTACHMENT" NIL)) "MIXED")"#;
            let meta = format!(
                "* 1 FETCH (UID 7 BODYSTRUCTURE {structure} BODY[HEADER] {{{}}}\r\n{header})\r\n",
                header.len()
            );
            peer.write_all(b"* OK ready\r\n").unwrap();
            for (expected, response) in [
                ("LOGIN", ""),
                ("UID FETCH 7 (UID BODYSTRUCTURE BODY.PEEK[HEADER])", &meta),
                (
                    "UID FETCH 7 (UID BODY.PEEK[1.1] BODY.PEEK[1.2])",
                    "* 1 FETCH (UID 7 BODY[1.1] {9}\r\nCaf=C3=A9 BODY[1.2] {9}\r\n<p>Hi</p>)\r\n",
                ),
                ("EXAMINE", "* 1 EXISTS\r\n* OK [UIDVALIDITY 42] valid\r\n"),
                ("UID FETCH 7 (UID BODYSTRUCTURE BODY.PEEK[HEADER])", &meta),
                (
                    "UID FETCH 7 (UID BODY.PEEK[2])",
                    "* 1 FETCH (UID 7 BODY[2] {4}\r\nAP9B)\r\n",
                ),
                ("EXAMINE", "* OK [UIDVALIDITY 43] changed\r\n"),
            ] {
                let mut line = String::new();
                input.read_line(&mut line).unwrap();
                let (tag, command) = line.trim_end().split_once(' ').unwrap();
                assert!(
                    command.starts_with(expected),
                    "{command:?} expected {expected:?}"
                );
                write!(peer, "{response}{tag} OK complete\r\n").unwrap();
            }
        });
        let path = std::env::temp_dir().join(format!(
            "mailman-part-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(async {
                let mut session = login(UnixStream::from_std(client)?, "fixture", "dummy").await?;
                let raw = crate::parts::readable(&mut session, 7).await?;
                let decoded = decode_messages(vec![(7, raw)])?;
                assert_eq!(decoded[0].fields[0], "Notes");
                assert_eq!(decoded[0].fields[3], "Café");
                assert_eq!(decoded[0].fields[4], "<p>Hi</p>");
                crate::parts::attachments(&mut session, "INBOX", 42, 7, Some(("2", &path))).await?;
                assert_eq!(std::fs::read(&path)?, [0, 255, 65]);
                std::fs::remove_file(&path)?;
                let error = crate::parts::attachments(&mut session, "INBOX", 42, 7, None)
                    .await
                    .unwrap_err();
                assert!(error.to_string().contains("UIDVALIDITY"));
                Ok::<_, SyncError>(())
            })?;
        server.join().unwrap();
        Ok(())
    }
}
