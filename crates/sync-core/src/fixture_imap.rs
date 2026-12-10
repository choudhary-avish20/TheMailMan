//! A loopback-only protocol probe for the Phase 0 fixture server.

use std::{
    io::{self, BufRead, BufReader, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    time::Duration,
};

pub fn list_folders(port: u16) -> io::Result<Vec<String>> {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let timeout = Duration::from_secs(5);
    let stream = TcpStream::connect_timeout(&address, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let mut connection = BufReader::new(stream);

    if !read_response(&mut connection)?.starts_with("* OK ") {
        return Err(io::Error::other("IMAP fixture rejected the connection"));
    }

    connection
        .get_mut()
        .write_all(b"A1 LOGIN fixture fixture\r\n")?;
    expect_ok(&read_response(&mut connection)?, "A1", "LOGIN")?;

    connection.get_mut().write_all(b"A2 LIST \"\" \"*\"\r\n")?;
    let mut folders = Vec::new();
    loop {
        let response = read_response(&mut connection)?;
        if let Some(name) = response.strip_prefix("* LIST () \"/\" ") {
            let quoted = name
                .strip_prefix('"')
                .and_then(|name| name.strip_suffix('"'))
                .ok_or_else(|| io::Error::other("Expected a quoted fixture folder"))?;
            let mut folder = String::new();
            let mut characters = quoted.chars();
            while let Some(character) = characters.next() {
                if character == '\\' {
                    let escaped = characters
                        .next()
                        .ok_or_else(|| io::Error::other("Incomplete fixture folder escape"))?;
                    folder.push(escaped);
                } else {
                    folder.push(character);
                }
            }
            folders.push(folder);
        } else {
            expect_ok(&response, "A2", "LIST")?;
            break;
        }
    }

    connection.get_mut().write_all(b"A3 LOGOUT\r\n")?;
    read_response(&mut connection)?;
    expect_ok(&read_response(&mut connection)?, "A3", "LOGOUT")?;
    Ok(folders)
}

fn read_response(connection: &mut BufReader<TcpStream>) -> io::Result<String> {
    let mut line = String::new();
    connection.read_line(&mut line)?;
    line.truncate(
        line.strip_suffix("\r\n")
            .ok_or_else(|| io::Error::other("Incomplete IMAP fixture response"))?
            .len(),
    );
    Ok(line)
}

fn expect_ok(response: &str, tag: &str, command: &str) -> io::Result<()> {
    let mut fields = response.split_whitespace();
    if fields.next() == Some(tag) && fields.next() == Some("OK") {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "IMAP fixture {command} failed: {response}"
        )))
    }
}
