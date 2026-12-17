//! Mailbox operations consumed by the HTTPS gateway over private stdin/stdout pipes.
use mailman_core::{
    ServerLogin,
    local_store::api::{self, Query},
    local_sync, submission,
};
use std::{io, path::Path};

pub type Error = Box<dyn std::error::Error + Send + Sync>;

pub async fn dispatch(path: &Path, fields: &[&str]) -> Result<Vec<String>, Error> {
    let query = match fields {
        ["initialize"] => {
            let (provider, user) = api::initialize(path)?;
            if provider.contains(['\n', '\r']) || user.contains(['\n', '\r']) {
                return Err(io::Error::other("Invalid profile").into());
            }
            return Ok(vec![provider, user]);
        }
        ["status"] => Query::Status,
        ["folders"] => Query::Folders,
        ["messages", folder, limit, offset] => {
            Query::Messages(folder, limit.parse()?, offset.parse()?)
        }
        ["detail", folder, validity, uid] => Query::Detail(folder, validity.parse()?, uid.parse()?),
        ["search", term, limit, offset] => Query::Search(term, limit.parse()?, offset.parse()?),
        ["changes", after, limit] => Query::Changes(after.parse()?, limit.parse()?),
        [op @ ("send" | "sync"), provider, user, password, rest @ ..] => {
            let auth = Some(ServerLogin {
                provider: provider.to_string(),
                username: user.to_string(),
                password: password.to_string(),
            });
            match (*op, rest) {
                ("sync", []) => local_sync::sync_with(path.to_owned(), auth).await?,
                ("send", [from, to, subject, body, sent]) => {
                    submission::send_with(
                        path,
                        from,
                        to,
                        subject,
                        body.to_string(),
                        (!sent.is_empty()).then_some(*sent),
                        auth,
                    )
                    .await?
                }
                _ => return Err(io::Error::other("Bad write request").into()),
            }
            return Ok(vec![]);
        }
        _ => return Err(io::Error::other("Invalid operation").into()),
    };
    Ok(api::query(path, query)?)
}
