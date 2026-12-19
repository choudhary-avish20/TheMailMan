//! Submit one message from the selected account. The password and body travel via stdin.
use crate::{
    account::servers,
    local_store,
    local_sync::{credentials, remember},
};
use std::{
    io::{self, Write},
    path::Path,
    process::{Command, Stdio},
};

type Error = Box<dyn std::error::Error + Send + Sync>;

pub async fn send(
    path: &Path,
    from: &str,
    to: &str,
    subject: &str,
    body: String,
    sent: Option<&str>,
) -> Result<(), Error> {
    send_with(path, from, to, subject, body, sent, None).await
}

pub async fn send_with(
    path: &Path,
    from: &str,
    to: &str,
    subject: &str,
    body: String,
    sent: Option<&str>,
    login: Option<crate::ServerLogin>,
) -> Result<(), Error> {
    let account = local_store::registered(path)?;
    let local_icloud = account.provider == "icloud"
        && !account.username.contains('@')
        && from.strip_suffix("@icloud.com") == Some(account.username.as_str());
    if (account.username != from && !local_icloud) || from.is_empty() {
        return Err(io::Error::other("From address must match the registered mailbox").into());
    }
    if body.trim().is_empty()
        || [from, to, subject, sent.unwrap_or("")]
            .iter()
            .any(|s| s.contains(char::is_control))
    {
        return Err(io::Error::other("Supply a nonempty body and single-line headers").into());
    }
    let (account, password, save) = match login {
        Some(auth) => {
            auth.check(&account)?;
            (account, auth.password, false)
        }
        None => credentials(account).await?,
    };
    let hosts = servers(&account.provider).unwrap();
    let sent = sent.unwrap_or(if account.provider == "icloud" {
        "Sent Messages"
    } else {
        ""
    });
    let mut child = Command::new("python3")
        .args([
            "-I",
            "-c",
            include_str!("submit.py"),
            hosts.smtp,
            &hosts.port.to_string(),
            hosts.imap,
            from,
            to,
            subject,
            sent,
        ])
        .stdin(Stdio::piped())
        .spawn()?;
    let mut pipe = child.stdin.take().unwrap();
    let result = writeln!(pipe, "{} {}", password.len(), body.len())
        .and_then(|_| pipe.write_all(password.as_bytes()))
        .and_then(|_| pipe.write_all(body.as_bytes()));
    drop(pipe);
    let status = child.wait()?;
    if status.code() == Some(4) {
        return Err(io::Error::other(
            "SMTP certificate check failed before submission. No message was sent.",
        )
        .into());
    }
    if !status.success() {
        return Err(io::Error::other(if status.code() == Some(3) {
            "SMTP accepted the message but Sent filing failed. Do not resend."
        } else {
            "Submission unsuccessful or uncertain. Check delivery before retrying."
        })
        .into());
    }
    result?;
    println!("SMTP accepted the message.");
    remember(account, password, save).await
}
