//! Reading one relation's rows: the statement, and the cursor that pages through it.

use crate::Connection;
use dbconn::{Cursor, CursorCancel, DbResult};

/// What a browse is asking for, as it crosses the boundary.
///
/// Owned, because the JSON it is decoded from is a C string the caller does not
/// keep; the borrowed [`dbconn::Browse`] is built from it a line later.
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct BrowseRequest {
    pub schema: String,
    pub relation: String,
    pub filter: Option<String>,
    pub order: Option<String>,
    /// Absent means "no key columns", which is a relation with no primary key
    /// rather than a caller who forgot.
    #[serde(default)]
    pub keys: Vec<String>,
    pub limit: Option<u32>,
}

/// The statement that reads one relation's rows, written by the connection's driver.
///
/// Written and not run: what comes back goes to the server through [`open_cursor`] (or
/// `db_query`), and can be shown to whoever is about to run it. The driver writes it
/// because a front end that assembled `SELECT * FROM "schema"."relation"` itself was
/// writing PostgreSQL for every database it could open.
pub fn statement(conn: &Connection, req: &BrowseRequest) -> String {
    conn.driver().browse(&dbconn::Browse {
        schema: &req.schema,
        relation: &req.relation,
        filter: req.filter.as_deref(),
        order: req.order.as_deref(),
        keys: &req.keys,
        limit: req.limit,
    })
}

/// Opens a cursor over `statement`, with the handle that stops it already taken out.
///
/// The session's `before_statement` runs first, as it does for `db_query`: in
/// manual-commit mode the browse belongs to the open transaction, and this is where
/// that transaction begins. The caller holds `conn.lane()` across this and across every
/// fetch; the canceller must not take it — it exists to interrupt whoever does.
pub async fn open_cursor(
    conn: &Connection,
    statement: &str,
    batch_rows: usize,
) -> DbResult<(Box<dyn Cursor>, Box<dyn CursorCancel>)> {
    conn.session()
        .before_statement(conn.driver().as_ref())
        .await?;
    cursor_and_canceller(conn, statement, batch_rows).await
}

/// The cursor and its canceller, without the session step: what `db_cursor` has always
/// done. It stays that way so that the C ABI's behaviour does not change as a side
/// effect of moving code; the transfer that opens a source cursor with it is not a
/// statement of the user's own.
pub async fn cursor_and_canceller(
    conn: &Connection,
    statement: &str,
    batch_rows: usize,
) -> DbResult<(Box<dyn Cursor>, Box<dyn CursorCancel>)> {
    let cursor = conn.driver().cursor(statement, batch_rows).await?;
    let cancel = cursor.canceller();
    Ok((cursor, cancel))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConnectRequest;
    use std::time::Duration;

    async fn run(conn: &Connection, sql: &str) {
        let mut stream = conn.driver().query(sql, 64).await.unwrap();
        while stream.next_batch().await.unwrap().is_some() {}
    }

    /// A SQLite file with `t(id, v)` holding `rows` rows, opened as the app opens it.
    async fn sqlite_with_rows(dir: &tempfile::TempDir, rows: usize) -> Connection {
        let path = dir.path().join("t.db");
        std::fs::File::create(&path).unwrap();
        let conn = Connection::open(ConnectRequest {
            url: format!("sqlite://{}", path.display()),
            bastion: None,
            timeout: Some(Duration::from_secs(10)),
        })
        .await
        .unwrap();
        run(&conn, "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)").await;
        run(
            &conn,
            &format!(
                "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < {rows}) \
                 INSERT INTO t SELECT x, 'v' || x FROM c"
            ),
        )
        .await;
        conn
    }

    fn request(filter: Option<&str>, order: Option<&str>, keys: &[&str]) -> BrowseRequest {
        BrowseRequest {
            schema: "main".into(),
            relation: "t".into(),
            filter: filter.map(str::to_owned),
            order: order.map(str::to_owned),
            keys: keys.iter().map(|k| k.to_string()).collect(),
            limit: None,
        }
    }

    #[test]
    fn a_request_without_keys_decodes_to_none() {
        let r = BrowseRequest::default();
        assert!(r.keys.is_empty());
        assert!(r.filter.is_none() && r.order.is_none() && r.limit.is_none());
    }

    #[tokio::test]
    async fn the_statement_is_the_drivers_with_filter_order_and_keys() {
        let dir = tempfile::tempdir().unwrap();
        let conn = sqlite_with_rows(&dir, 3).await;
        assert_eq!(
            statement(&conn, &request(None, None, &[])),
            "SELECT * FROM main.t"
        );
        assert_eq!(
            statement(&conn, &request(Some("id > 1"), Some("v DESC"), &["id"])),
            "SELECT * FROM main.t WHERE id > 1 ORDER BY v DESC, id"
        );
    }

    #[tokio::test]
    async fn the_cursor_pages_in_order_and_ends() {
        let dir = tempfile::tempdir().unwrap();
        let conn = sqlite_with_rows(&dir, 25).await;
        let sql = statement(&conn, &request(None, None, &["id"]));
        let (mut cursor, _cancel) = open_cursor(&conn, &sql, 10).await.unwrap();
        assert_eq!(cursor.schema().fields().len(), 2);
        let mut sizes = Vec::new();
        let mut first_ids = Vec::new();
        while let Some(batch) = cursor.fetch().await.unwrap() {
            sizes.push(batch.num_rows());
            let ids = batch
                .column(0)
                .as_any()
                .downcast_ref::<arrow::array::Int64Array>()
                .unwrap();
            first_ids.push(ids.value(0));
        }
        assert_eq!(sizes, [10, 10, 5]);
        assert_eq!(first_ids, [1, 11, 21], "no repeated or skipped rows");
        cursor.close().await.unwrap();
    }

    /// Stop: the canceller taken out when the cursor opened ends the fetch without the lane.
    #[tokio::test]
    async fn the_canceller_does_not_need_the_lane_and_a_cancelled_cursor_stops() {
        let dir = tempfile::tempdir().unwrap();
        let conn = sqlite_with_rows(&dir, 50_000).await;
        let sql = statement(&conn, &request(None, None, &["id"]));
        let _lane = conn.lane().await; // held, as a running fetch holds it
        let (mut cursor, cancel) = open_cursor(&conn, &sql, 100).await.unwrap();
        assert!(cursor.fetch().await.unwrap().is_some());
        // The lane is still ours: if cancel needed it this would never return.
        tokio::time::timeout(Duration::from_secs(5), cancel.cancel())
            .await
            .expect("cancel must not wait for the lane")
            .unwrap();
        let mut rows = 100;
        let outcome = loop {
            match cursor.fetch().await {
                Ok(Some(b)) => rows += b.num_rows(),
                other => break other.map(|o| o.map(|_| ())),
            }
        };
        match outcome {
            Err(e) => assert!(e.is_cancelled(), "a failure other than the cancel: {e}"),
            Ok(_) => assert!(
                rows < 50_000,
                "the cursor read every row after it was cancelled"
            ),
        }
    }

    /// Needs `make db-up && make db-seed` (`public.bench_wide`, 1M rows; `public.no_key`, 250k rows
    /// with no key). Run with `--ignored`.
    #[tokio::test]
    #[ignore = "requires the benchmark database (make db-up db-seed)"]
    async fn postgres_pages_the_seeded_tables_and_stops() {
        let url = std::env::var("PG_CONN")
            .unwrap_or_else(|_| "postgres://bench:bench@127.0.0.1:55432/bench".into());
        let conn = Connection::open(ConnectRequest {
            url,
            bastion: None,
            timeout: Some(Duration::from_secs(10)),
        })
        .await
        .unwrap();
        // A table with a key gets a total order from it; one without gets none and still pages.
        for (relation, keys) in [("bench_wide", vec!["id".to_string()]), ("no_key", vec![])] {
            let sql = statement(
                &conn,
                &BrowseRequest {
                    schema: "public".into(),
                    relation: relation.into(),
                    keys,
                    ..BrowseRequest::default()
                },
            );
            let (mut cursor, cancel) = open_cursor(&conn, &sql, 8192).await.unwrap();
            let mut rows = 0;
            for _ in 0..3 {
                rows += cursor.fetch().await.unwrap().expect("a page").num_rows();
            }
            assert_eq!(rows, 3 * 8192, "{relation}");
            cancel.cancel().await.unwrap();
            cursor.close().await.unwrap();
        }
    }
}
