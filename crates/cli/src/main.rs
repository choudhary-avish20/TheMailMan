use std::{env, io, path::PathBuf, process::ExitCode};

#[derive(Debug)]
enum CliError {
    Usage,
    Sync(Box<dyn std::error::Error + Send + Sync>),
    Imap(io::Error),
    ReadFixture { path: PathBuf, source: io::Error },
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(CliError::Usage) => {
            eprintln!("Usage: mailman-cli list-folders <fixture-path>");
            eprintln!("       mailman-cli list-imap-folders <fixture-port>");
            eprintln!("       mailman-cli sync <database-path>");
            ExitCode::from(2)
        }
        Err(CliError::Sync(error)) => {
            eprintln!("Could not sync local mailbox: {error}");
            ExitCode::FAILURE
        }
        Err(CliError::Imap(error)) => {
            eprintln!("Could not list IMAP fixture folders: {error}");
            ExitCode::FAILURE
        }
        Err(CliError::ReadFixture { path, source }) => {
            eprintln!("Could not read {path:?}: {source}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), CliError> {
    let mut args = env::args_os().skip(1);
    let (Some(command), Some(path), None) = (args.next(), args.next(), args.next()) else {
        return Err(CliError::Usage);
    };

    if command == "sync" {
        return mailman_core::local_sync::sync_mailbox(PathBuf::from(path))
            .await
            .map_err(CliError::Sync);
    }

    if command == "list-imap-folders" {
        let port = path
            .to_str()
            .and_then(|value| value.parse::<u16>().ok())
            .filter(|port| *port != 0)
            .ok_or(CliError::Usage)?;
        // Keep the blocking fixture socket off Tokio's runtime thread.
        let folders =
            tokio::task::spawn_blocking(move || mailman_core::fixture_imap::list_folders(port))
                .await
                .map_err(|error| CliError::Imap(io::Error::other(error)))?
                .map_err(CliError::Imap)?;
        for folder in folders {
            println!("{folder}");
        }
        return Ok(());
    }

    if command != "list-folders" {
        return Err(CliError::Usage);
    }

    let path = PathBuf::from(path);
    let fixture = match tokio::fs::read_to_string(&path).await {
        Ok(contents) => contents,
        Err(source) => {
            return Err(CliError::ReadFixture { path, source });
        }
    };
    for folder in mailman_core::parse_folders(&fixture) {
        println!("{folder}");
    }
    Ok(())
}
