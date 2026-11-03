//! Running one statement the user typed.

use crate::Connection;
use dbconn::{DbResult, ResultStream};

/// Starts `statement` and returns its result, to be read a batch at a time.
///
/// The session's `before_statement` runs first, so that in manual-commit mode the statement
/// belongs to the open transaction and this is where that transaction begins. The caller holds
/// `conn.lane()` across this and across every `next_batch` — a result is read from the same
/// session that ran it, and the lane is what keeps another statement out in between. It is not
/// taken here: `tokio::sync::Mutex` is not re-entrant, so a caller that holds it for the whole
/// read would deadlock against a `run` that took it too. Stopping goes through
/// `conn.driver().cancel()`, which does not take the lane.
///
/// An execution failure may surface from the first `next_batch` rather than from here (see
/// `Driver::query`), so a successful return does not establish that the statement worked.
pub async fn run(
    conn: &Connection,
    statement: &str,
    batch_rows: usize,
) -> DbResult<Box<dyn ResultStream>> {
    conn.session()
        .before_statement(conn.driver().as_ref())
        .await?;
    conn.driver().query(statement, batch_rows).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConnectRequest;

    async fn sqlite() -> (tempfile::TempDir, Connection) {
        let dir = tempfile::tempdir().expect("a temp dir");
        let path = dir.path().join("q.db");
        std::fs::File::create(&path).expect("an empty file");
        let conn = Connection::open(ConnectRequest {
            url: format!("sqlite://{}", path.display()),
            bastion: None,
            timeout: None,
        })
        .await
        .unwrap_or_else(|e| panic!("sqlite should open: {e}"));
        (dir, conn)
    }

    #[tokio::test]
    async fn a_select_streams_its_rows() {
        let (_dir, conn) = sqlite().await;
        let mut stream = run(&conn, "SELECT 1 AS a UNION ALL SELECT 2", 100)
            .await
            .expect("the statement starts");
        assert_eq!(stream.schema().fields().len(), 1);
        let mut rows = 0;
        while let Some(batch) = stream.next_batch().await.expect("a batch") {
            rows += batch.num_rows();
        }
        assert_eq!(rows, 2);
    }

    #[tokio::test]
    async fn a_syntax_error_fails_either_here_or_on_the_first_batch() {
        let (_dir, conn) = sqlite().await;
        let failed = match run(&conn, "SELEC 1", 100).await {
            Err(e) => e,
            Ok(mut s) => s.next_batch().await.expect_err("a syntax error must fail"),
        };
        assert!(!failed.is_cancelled());
        assert!(!failed.to_string().is_empty());
    }
}
