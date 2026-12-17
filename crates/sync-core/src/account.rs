//! Account profiles and the certificate-checked transport for remote IMAP.

use std::{
    io,
    os::{fd::OwnedFd, unix::net::UnixStream as StdUnixStream},
    process::{Child, Command, Stdio},
};

use tokio::net::UnixStream;

pub(crate) struct Account {
    pub provider: String,
    pub username: String,
}

pub(crate) struct Servers<'a> {
    pub imap: &'a str,
    pub smtp: &'a str,
    pub port: u16,
}

fn valid_host(host: &str) -> bool {
    host.len() <= 253
        && host.contains('.')
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

// Keep both endpoints in the provider key so a changed host cannot reuse a saved secret.
pub(crate) fn servers(provider: &str) -> Option<Servers<'_>> {
    let (imap, smtp, port) = match provider {
        "yahoo" => ("imap.mail.yahoo.com", "smtp.mail.yahoo.com", 465),
        "icloud" => ("imap.mail.me.com", "smtp.mail.me.com", 587),
        _ => {
            let mut parts = provider.strip_prefix("custom:")?.split(':');
            let (imap, smtp, port) = (parts.next()?, parts.next()?, parts.next()?.parse().ok()?);
            if !valid_host(imap)
                || !valid_host(smtp)
                || !matches!(port, 465 | 587)
                || parts.next().is_some()
            {
                return None;
            }
            (imap, smtp, port)
        }
    };
    Some(Servers { imap, smtp, port })
}

pub(crate) fn prompt_password() -> io::Result<String> {
    let output = Command::new("python3")
        .args([
            "-c",
            "import getpass, os, warnings; os.close(os.open('/dev/tty', os.O_RDWR)); warnings.simplefilter('error', getpass.GetPassWarning); print(getpass.getpass('App-specific password: '))",
        ])
        .stderr(Stdio::inherit())
        .output()?;
    let mut password = String::from_utf8(output.stdout).map_err(io::Error::other)?;
    if !output.status.success() || password.pop() != Some('\n') || password.is_empty() {
        return Err(io::Error::other(
            "Enter an app-specific password in an interactive terminal",
        ));
    }
    Ok(password)
}

pub(crate) struct TlsProcess(Child);

impl TlsProcess {
    pub(crate) fn connect(host: &str, port: u16) -> io::Result<(Self, UnixStream)> {
        // Plaintext IMAP stays on a private socket pair inherited by OpenSSL.
        let (local, pipe) = StdUnixStream::pair()?;
        local.set_nonblocking(true)?;
        let local = UnixStream::from_std(local)?;
        let input: OwnedFd = pipe.try_clone()?.into();
        let output: OwnedFd = pipe.into();
        let child = Command::new("openssl")
            .args([
                "s_client",
                "-quiet",
                "-nocommands",
                "-min_protocol",
                "TLSv1.2",
                "-verify_return_error",
                "-verify_hostname",
                host,
                "-servername",
                host,
                "-connect",
                &format!("{host}:{port}"),
            ])
            .stdin(Stdio::from(input))
            .stdout(Stdio::from(output))
            .stderr(Stdio::inherit())
            .spawn()?;
        Ok((Self(child), local))
    }
}

impl Drop for TlsProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
