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

/// Non-interactive credentials from the server vault, bound to the original mailbox.
pub struct ServerLogin {
    pub provider: String,
    pub username: String,
    pub password: String,
}

impl ServerLogin {
    fn check(&self, profile: &account::Account) -> std::io::Result<()> {
        if profile.provider != self.provider
            || profile.username != self.username
            || account::servers(&self.provider).is_none()
            || self.password.is_empty()
        {
            return Err(std::io::Error::other("Invalid server credential binding"));
        }
        Ok(())
    }
}
