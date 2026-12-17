use std::{env, ffi::OsString, io, path::PathBuf, process::ExitCode};

use mailman_core::local_store;

#[derive(Debug)]
enum CliError {
    Usage,
    Database(io::Error),
    Mail(Box<dyn std::error::Error + Send + Sync>),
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
            eprintln!("       mailman-cli add-account <database-path> <yahoo|icloud> <username>");
            #[cfg(target_os = "macos")]
            eprintln!("       mailman-cli forget-password <database-path>");
            eprintln!(
                "       mailman-cli add-account <db> custom <email> <imap-host> <smtp-host> <465|587>"
            );
            eprintln!(
                "       mailman-cli send <db> --from <address> --to <address> --subject <subject> [--sent-folder <folder>] < body.txt"
            );
            eprintln!("       mailman-cli attachments <db> <folder> <uid>");
            eprintln!("       mailman-cli fetch-attachment <db> <folder> <uid> <part> <new-file>");
            eprintln!("       mailman-cli sync <database-path>");
            eprintln!("       mailman-cli list <database-path> [folder]");
            eprintln!("       mailman-cli search <database-path> <terms...>");
            eprintln!("       mailman-cli show <database-path> <folder> <uid> [--html]");
            ExitCode::from(2)
        }
        Err(CliError::Database(error)) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
        Err(CliError::Mail(error)) => {
            eprintln!("Mail operation failed: {error}");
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
    let command = args.next().ok_or(CliError::Usage)?;
    let path = args.next().ok_or(CliError::Usage)?;
    let remaining: Vec<_> = args.collect();

    match command.to_str() {
        #[cfg(target_os = "macos")]
        Some("forget-password") if remaining.is_empty() => {
            local_store::forget_password(&PathBuf::from(path)).map_err(CliError::Database)?;
            println!("No saved app password remains for this account.");
            return Ok(());
        }
        Some("send") => {
            let [
                from_flag,
                from,
                to_flag,
                to,
                subject_flag,
                subject,
                extra @ ..,
            ] = remaining.as_slice()
            else {
                return Err(CliError::Usage);
            };
            if from_flag != "--from" || to_flag != "--to" || subject_flag != "--subject" {
                return Err(CliError::Usage);
            }
            let folder = match extra {
                [] => None,
                [flag, name] if flag == "--sent-folder" && !name.is_empty() => Some(utf8(name)?),
                _ => return Err(CliError::Usage),
            };
            let body = io::read_to_string(io::stdin()).map_err(CliError::Database)?;
            return mailman_core::submission::send(
                &PathBuf::from(path),
                utf8(from)?,
                utf8(to)?,
                utf8(subject)?,
                body,
                folder,
            )
            .await
            .map_err(CliError::Mail);
        }
        Some(cmd @ ("attachments" | "fetch-attachment")) => {
            let [folder, uid, extra @ ..] = remaining.as_slice() else {
                return Err(CliError::Usage);
            };
            let uid = utf8(uid)?
                .parse::<u32>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or(CliError::Usage)?;
            let download = match (cmd, extra) {
                ("attachments", []) => None,
                ("fetch-attachment", [part, dest]) => {
                    Some((utf8(part)?, std::path::Path::new(dest)))
                }
                _ => return Err(CliError::Usage),
            };
            return mailman_core::local_sync::attachments(
                path.into(),
                utf8(folder)?,
                uid,
                download,
            )
            .await
            .map_err(CliError::Mail);
        }
        Some("sync") if remaining.is_empty() => {
            return mailman_core::local_sync::sync_mailbox(PathBuf::from(path))
                .await
                .map_err(CliError::Mail);
        }
        Some(command @ ("add-account" | "list" | "show" | "search")) => {
            return browse_or_register(command, PathBuf::from(path), &remaining);
        }
        _ if !remaining.is_empty() => return Err(CliError::Usage),
        _ => {}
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

fn browse_or_register(command: &str, path: PathBuf, args: &[OsString]) -> Result<(), CliError> {
    match (command, args) {
        ("add-account", [kind, username, imap, smtp, port]) if kind == "custom" => {
            let provider = format!("custom:{}:{}:{}", utf8(imap)?, utf8(smtp)?, utf8(port)?);
            local_store::add_account(&path, &provider, utf8(username)?)
                .map_err(CliError::Database)?;
            println!("Custom mailbox registered. Run sync to sign in.");
        }
        ("add-account", [provider, username]) if provider == "yahoo" || provider == "icloud" => {
            local_store::add_account(&path, utf8(provider)?, utf8(username)?)
                .map_err(CliError::Database)?;
            println!("Account added. Run sync to sign in with an app-specific password.");
        }
        ("list", []) => {
            for row in local_store::list_folders(&path).map_err(CliError::Database)? {
                print_row(&row);
            }
        }
        ("list", [folder]) => {
            let rows =
                local_store::list_messages(&path, utf8(folder)?).map_err(CliError::Database)?;
            println!("UID\tDate\tFrom\tSubject\tFlags");
            for row in rows {
                print_row(&row);
            }
        }
        ("search", [_, ..]) => {
            let query = args
                .iter()
                .map(utf8)
                .collect::<Result<Vec<_>, _>>()?
                .join(" ");
            if query.trim().is_empty() {
                return Err(CliError::Usage);
            }
            let rows = local_store::search_messages(&path, &query).map_err(CliError::Database)?;
            if rows.is_empty() {
                println!("No matching messages.");
                return Ok(());
            }
            println!("Folder\tUID\tDate\tFrom\tSubject\tFlags");
            for row in rows {
                print_row(&row);
            }
        }
        ("show", [folder, uid, options @ ..]) => {
            let html = match options {
                [] => false,
                [flag] if flag == "--html" => true,
                _ => return Err(CliError::Usage),
            };
            let uid = utf8(uid)?
                .parse::<u32>()
                .ok()
                .filter(|uid| *uid != 0)
                .ok_or(CliError::Usage)?;
            if html {
                let fragment = local_store::show_html(&path, utf8(folder)?, uid)
                    .map_err(CliError::Database)?;
                println!("{}", display_text(&fragment, true));
                return Ok(());
            }
            let row =
                local_store::show_message(&path, utf8(folder)?, uid).map_err(CliError::Database)?;
            let [subject, sender, date, flags, body] = row.as_slice() else {
                return Err(CliError::Database(io::Error::other(
                    "Invalid stored message",
                )));
            };
            for (label, value) in [
                ("Subject", subject),
                ("From", sender),
                ("Date", date),
                ("Flags", flags),
            ] {
                println!("{label}: {}", display_text(value, false));
            }
            println!("\n{}", display_text(body, true));
        }
        _ => return Err(CliError::Usage),
    }
    Ok(())
}

fn utf8(value: &OsString) -> Result<&str, CliError> {
    value.to_str().ok_or(CliError::Usage)
}

fn print_row(row: &[String]) {
    println!(
        "{}",
        row.iter()
            .map(|value| display_text(value, false))
            .collect::<Vec<_>>()
            .join("\t")
    );
}

fn display_text(text: &str, multiline: bool) -> String {
    text.chars()
        .map(|ch| match ch {
            '\n' | '\t' if multiline => ch,
            '\r' if multiline => ' ',
            ch if ch.is_control() => ' ',
            ch => ch,
        })
        .collect()
}
