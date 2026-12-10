pub mod fixture_imap;

/// Returns a borrowed folder name for each nonempty line in the fixture.
pub fn parse_folders(fixture: &str) -> Vec<&str> {
    fixture
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect()
}
