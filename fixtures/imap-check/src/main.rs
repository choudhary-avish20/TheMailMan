use std::{error::Error, io, net::Ipv4Addr, time::Duration};

use futures_util::TryStreamExt;
use tokio::{net::TcpStream, time::timeout};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let folders = timeout(Duration::from_secs(10), list_folders()).await??;
    if !folders
        .iter()
        .any(|name| name.eq_ignore_ascii_case("INBOX"))
    {
        return Err(io::Error::other("The test server did not list INBOX").into());
    }
    for name in folders {
        println!("{name}");
    }
    Ok(())
}

async fn list_folders() -> Result<Vec<String>, Box<dyn Error>> {
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, 1144)).await?;
    let mut client = async_imap::Client::new(stream);
    client
        .read_response()
        .await?
        .ok_or_else(|| io::Error::other("No greeting from the test server"))?;

    let mut session = client
        .login("fixture", "mailman-local-test")
        .await
        .map_err(|(error, _)| error)?;

    let folders = session
        .list(Some(""), Some("*"))
        .await?
        .map_ok(|folder| folder.name().to_owned())
        .try_collect()
        .await?;
    session.logout().await?;
    Ok(folders)
}
