//! Select only readable MIME sections during sync. Re-read structure for explicit downloads.
use crate::local_sync::SyncError;
use async_imap::Session;
use futures_util::TryStreamExt;
use imap_proto::{BodyStructure, ContentEncoding, SectionPath};
use std::{
    fs::OpenOptions,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    process::{Command, Stdio},
};
use tokio::io::{AsyncRead, AsyncWrite};

struct Part {
    path: Vec<u32>,
    kind: String,
    name: Option<String>,
    charset: String,
    encoding: String,
    size: u32,
    readable: bool,
}
impl Part {
    fn id(&self) -> String {
        self.path
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(".")
    }
}

fn collect(body: &BodyStructure<'_>, path: Vec<u32>, attached: bool, parts: &mut Vec<Part>) {
    use BodyStructure::*;
    let common = match body {
        Basic { common, .. }
        | Message { common, .. }
        | Text { common, .. }
        | Multipart { common, .. } => common,
    };
    let disposition = common.disposition.as_ref();
    let params = common.ty.params.iter().flatten();
    let name = disposition
        .into_iter()
        .flat_map(|d| d.params.iter().flatten())
        .chain(params.clone())
        .find(|(k, _)| {
            matches!(
                k.to_ascii_lowercase().split('*').next(),
                Some("filename" | "name")
            )
        })
        .map(|(_, v)| v.to_string());
    let attached = attached
        || name.is_some()
        || disposition.is_some_and(|d| !d.ty.eq_ignore_ascii_case("inline"));
    let other = match body {
        Multipart { bodies, .. } => {
            for (i, child) in bodies.iter().enumerate() {
                let mut sub = path.clone();
                sub.push(i as u32 + 1);
                collect(child, sub, attached, parts);
            }
            return;
        }
        Basic { other, .. } | Text { other, .. } | Message { other, .. } => other,
    };
    let kind = format!("{}/{}", common.ty.ty, common.ty.subtype).to_ascii_lowercase();
    let readable = !attached && matches!(kind.as_str(), "text/plain" | "text/html");
    let charset = params
        .filter(|(k, _)| k.eq_ignore_ascii_case("charset"))
        .map(|(_, v)| v.to_string())
        .next()
        .filter(|s| {
            !s.is_empty()
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        })
        .unwrap_or_else(|| "utf-8".into());
    let encoding = match &other.transfer_encoding {
        ContentEncoding::Base64 => "base64",
        ContentEncoding::QuotedPrintable => "quoted-printable",
        ContentEncoding::Other(value) => value.as_ref(),
        _ => "binary",
    }
    .to_ascii_lowercase();
    parts.push(Part {
        path: if path.is_empty() { vec![1] } else { path },
        kind,
        name,
        charset,
        encoding,
        size: other.octets,
        readable,
    });
}

async fn inspect<T: AsyncRead + AsyncWrite + Unpin + std::fmt::Debug + Send>(
    session: &mut Session<T>,
    uid: u32,
) -> Result<(Vec<u8>, Vec<Part>), SyncError> {
    let mut stream = std::pin::pin!(
        session
            .uid_fetch(uid.to_string(), "(UID BODYSTRUCTURE BODY.PEEK[HEADER])")
            .await?
    );
    let mut result = None;
    while let Some(row) = stream.try_next().await? {
        if row.uid != Some(uid) {
            continue;
        }
        if let (Some(header), Some(body)) = (row.header(), row.bodystructure()) {
            let mut parts = Vec::new();
            collect(body, vec![], false, &mut parts);
            result = Some((header.to_vec(), parts));
        }
    }
    result.ok_or_else(|| {
        io::Error::other(format!("Missing header or BODYSTRUCTURE for UID {uid}")).into()
    })
}

async fn payloads<T: AsyncRead + AsyncWrite + Unpin + std::fmt::Debug + Send>(
    session: &mut Session<T>,
    uid: u32,
    parts: &[&Part],
) -> Result<Vec<Vec<u8>>, SyncError> {
    if parts.is_empty() {
        return Ok(vec![]);
    }
    let request = parts
        .iter()
        .map(|p| format!("BODY.PEEK[{}]", p.id()))
        .collect::<Vec<_>>()
        .join(" ");
    let mut stream = std::pin::pin!(
        session
            .uid_fetch(uid.to_string(), format!("(UID {request})"))
            .await?
    );
    let mut data = vec![None; parts.len()];
    while let Some(row) = stream.try_next().await? {
        if row.uid != Some(uid) {
            continue;
        }
        for (part, slot) in parts.iter().zip(&mut data) {
            if let Some(bytes) = row.section(&SectionPath::Part(part.path.clone(), None)) {
                *slot = Some(bytes.to_vec());
            }
        }
    }
    data.into_iter()
        .map(|v| v.ok_or_else(|| io::Error::other(format!("Missing section for UID {uid}")).into()))
        .collect()
}

pub(super) async fn readable<T: AsyncRead + AsyncWrite + Unpin + std::fmt::Debug + Send>(
    session: &mut Session<T>,
    uid: u32,
) -> Result<Vec<u8>, SyncError> {
    let (header, parts) = inspect(session, uid).await?;
    let selected = parts.iter().filter(|p| p.readable).collect::<Vec<_>>();
    let data = payloads(session, uid, &selected).await?;
    // Length framing keeps the original headers separate from the selected transfer-encoded parts.
    let mut raw = format!("\0parts {}\n", header.len()).into_bytes();
    raw.extend(header);
    for (part, bytes) in selected.into_iter().zip(data) {
        if !matches!(
            part.encoding.as_str(),
            "base64" | "quoted-printable" | "binary" | "7bit" | "8bit"
        ) {
            return Err(io::Error::other("Unknown text transfer encoding").into());
        }
        writeln!(
            raw,
            "{} {} {} {}",
            bytes.len(),
            part.kind,
            part.charset,
            part.encoding
        )?;
        raw.extend(bytes);
    }
    Ok(raw)
}

pub(super) async fn attachments<T: AsyncRead + AsyncWrite + Unpin + std::fmt::Debug + Send>(
    session: &mut Session<T>,
    folder: &str,
    validity: u32,
    uid: u32,
    download: Option<(&str, &Path)>,
) -> Result<(), SyncError> {
    if session.examine(folder).await?.uid_validity != Some(validity) {
        return Err(io::Error::other("Folder UIDVALIDITY changed. Sync again.").into());
    }
    let (_, parts) = inspect(session, uid).await?;
    let mut files = parts.iter().filter(|p| !p.readable);
    if let Some((id, path)) = download {
        let part = files
            .find(|p| p.id() == id)
            .ok_or_else(|| io::Error::other("Unknown attachment section"))?;
        let mut data = payloads(session, uid, &[part]).await?;
        let bytes = data.pop().unwrap();
        let decoded = decode_file(&part.encoding, bytes)?;
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(path)?;
        if let Err(err) = file.write_all(&decoded) {
            let _ = std::fs::remove_file(path);
            return Err(err.into());
        }
        println!("Saved {} bytes.", decoded.len());
    } else {
        println!("Part\tType\tEncoded bytes\tName");
        for part in files {
            println!(
                "{}\t{}\t{}\t{}",
                part.id(),
                part.kind.escape_debug(),
                part.size,
                part.name.as_deref().unwrap_or("-").escape_debug()
            );
        }
    }
    Ok(())
}

fn decode_file(encoding: &str, bytes: Vec<u8>) -> Result<Vec<u8>, SyncError> {
    let script = match encoding {
        "binary" | "7bit" | "8bit" => return Ok(bytes),
        "base64" => {
            "import sys,base64;sys.stdout.buffer.write(base64.b64decode(b''.join(sys.stdin.buffer.read().split()),validate=True))"
        }
        "quoted-printable" => {
            "import sys,quopri;sys.stdout.buffer.write(quopri.decodestring(sys.stdin.buffer.read()))"
        }
        _ => return Err(io::Error::other("Unsupported attachment encoding").into()),
    };
    let mut child = Command::new("python3")
        .args(["-I", "-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let written = child.stdin.take().unwrap().write_all(&bytes);
    let output = child.wait_with_output()?;
    written?;
    if !output.status.success() {
        return Err(io::Error::other("Invalid attachment data").into());
    }
    Ok(output.stdout)
}
