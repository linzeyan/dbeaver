//! What the Structure tab asks of a connection beyond the plain metadata calls.

use crate::Connection;
use dbconn::{DbError, DbResult};

/// The `CREATE` statement for one relation, written by the dialect's DDL writer from what the
/// driver reports. Needs a dialect (MongoDB and Redis have none) and a relation that `relations`
/// lists under `schema`. The caller holds `conn.lane()`.
pub async fn ddl(conn: &Connection, schema: &str, relation: &str) -> DbResult<String> {
    let Some(dialect) = conn.dialect() else {
        return Err(DbError::new(
            "this build does not write DDL for this database",
        ));
    };
    let listed = conn.driver().relations(schema).await?;
    match listed.into_iter().find(|info| info.name == relation) {
        Some(info) => dbddl::definition(conn.driver().as_ref(), dialect, &info).await,
        None => Err(DbError::new(format!("{schema}.{relation} is not there"))),
    }
}
