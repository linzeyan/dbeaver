//! Row edits as statements: written here, run by the caller through `query`.

use crate::Connection;
use dbconn::{DbResult, RowEdits};

/// The statements that carry `edits` out on this connection.
///
/// The connection's own dialect and not a front end's guess: an UPDATE written in
/// PostgreSQL's quoting for another database is a statement somebody's data goes into.
/// With a dialect, `dbedit` composes the SQL. Without one (MongoDB, Redis),
/// `Driver::write_rows` is asked — it **returns** the statements it would run and sends
/// nothing, so they are executed through `query` like every other statement, inside the
/// session's transaction.
pub async fn statements(conn: &Connection, edits: &RowEdits) -> DbResult<Vec<String>> {
    match conn.dialect() {
        Some(dialect) => dbedit::statements(conn.driver().as_ref(), dialect, edits).await,
        None => conn.driver().write_rows(edits).await,
    }
}
