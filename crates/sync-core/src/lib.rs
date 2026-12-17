mod account;
#[cfg(target_os = "macos")]
mod keychain;

pub mod local_store;
mod sqlite;

pub mod fixture_imap;
pub mod local_sync;

/// Returns a borrowed folder name for each nonempty line in the fixture.
pub fn parse_folders(fixture: &str) -> Vec<&str> {
    fixture
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect()
}

mod parts;
pub mod submission;
