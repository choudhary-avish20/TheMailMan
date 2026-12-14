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

pub(crate) fn provider_host(provider: &str) -> Option<&'static str> {
    match provider {
        "yahoo" => Some("imap.mail.yahoo.com"),
        "icloud" => Some("imap.mail.me.com"),
        _ => None,
    }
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
