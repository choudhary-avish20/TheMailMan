//! Bounded account-scoped queries. SQLite encodes each row as a JSON object.
use super::{existing_database, open_mailbox, search_expression, sqlite_text};
use std::{io, path::Path};

pub fn initialize(path: &Path) -> io::Result<(String, String)> {
    if !path.is_file() {
        return Err(io::Error::from(io::ErrorKind::NotFound));
    }
    super::registered(path)?;
    let (_, account) = open_mailbox(path)?;
    Ok((account.provider, account.username))
}

pub enum Query<'a> {
    Folders,
    Messages(&'a str, u32, u32),
    Detail(&'a str, u32, u32),
    Search(&'a str, u32, u32),
    Changes(i64, u32),
    Status,
}

pub fn query(path: &Path, request: Query<'_>) -> io::Result<Vec<String>> {
    let db = existing_database(path)?;
    let summary = "'folder',m.folder,'validity',m.uid_validity,'uid',m.uid,
                   'subject',m.subject,'sender',m.sender,'date',m.sent_date,'flags',m.flags";
    // Page queries can include one extra row to detect the next page.
    let sql = match request {
        Query::Status => "SELECT json_object(
            'revision',COALESCE((SELECT revision FROM local_inbox_state WHERE id=1),0),
            'cursor',COALESCE(max(cursor),0)) FROM mail_changes".into(),
        Query::Folders => "SELECT json_object(
            'name',f.name,'validity',f.uid_validity,'count',count(m.uid))
            FROM local_folders f LEFT JOIN local_messages m ON m.folder=f.name
            GROUP BY f.name ORDER BY f.name".into(),
        Query::Messages(folder, limit, offset) => format!(
            "SELECT json_object({summary}) FROM local_messages m WHERE m.folder={}
             ORDER BY uid DESC LIMIT {} OFFSET {offset}",
            sqlite_text(folder), limit.min(101)
        ),
        Query::Detail(folder, validity, uid) => format!(
            "SELECT json_object({summary},'body',m.body,'html',m.body_html)
             FROM local_messages m WHERE m.folder={} AND m.uid_validity={validity} AND m.uid={uid}",
            sqlite_text(folder)
        ),
        Query::Search(q, limit, offset) => format!(
            "SELECT json_object({summary}) FROM local_search
             JOIN local_messages m ON m.rowid=local_search.rowid WHERE local_search MATCH {}
             ORDER BY local_search.rank,m.folder,m.uid DESC LIMIT {} OFFSET {offset}",
            search_expression(q)?, limit.min(101)
        ),
        Query::Changes(after, limit) => format!(
            "SELECT json_object('cursor',cursor,'kind',kind,'folder',folder,'validity',validity,'uid',uid)
             FROM mail_changes WHERE cursor>{after} ORDER BY cursor LIMIT {}",
            limit.min(101)
        ),
    };
    db.rows(&sql)?
        .into_iter()
        .map(|mut row| row.pop().ok_or_else(|| io::Error::other("Empty SQL row")))
        .collect()
}
