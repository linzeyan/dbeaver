//! Reading one relation's rows: the statement, the cursor that reads it, and one page of it.

use crate::Connection;
use arrow::array::RecordBatch;
use arrow::datatypes::SchemaRef;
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
    /// Absent means "not a page", which is not the same as a page that starts at
    /// row zero; see [`dbconn::Browse::offset`].
    #[serde(default)]
    pub offset: Option<u64>,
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
        offset: req.offset,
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

/// One page of a relation, with nothing left open behind it.
pub struct Page {
    /// The statement that was run, for whoever shows it or records it.
    pub statement: String,
    pub schema: SchemaRef,
    /// At most the rows asked for.
    pub batches: Vec<RecordBatch>,
    /// Whether the relation has a row after the last one here.
    pub more: bool,
}

/// The most rows one fetch of a page read asks its cursor for.
const PAGE_BATCH_ROWS: usize = 8192;

/// Reads rows `offset .. offset + rows` of `req` and closes the cursor before returning.
///
/// The reason this exists instead of a cursor the caller keeps: a cursor that is not read to
/// its end keeps its transaction, and on PostgreSQL that is ACCESS SHARE on the relation for
/// as long as somebody is looking at its rows — every other connection's ALTER or DROP waits
/// behind a grid. Here the statement is bounded, read, and let go of, so what a caller holds
/// afterwards is rows and nothing on the server.
///
/// One row more than `rows` is asked for and not returned: whether it came is what
/// [`Page::more`] says, which is how a caller knows there is a next page without counting
/// the relation. `req`'s own `limit` and `offset` are not read.
///
/// Where the driver writes the offset into its statement the server skips the rows. Where it
/// cannot (`capabilities().browse_skips_rows` is false) the statement is the unbounded browse
/// and the rows before the page are read and dropped here — correct, and as slow as the page
/// is far in; the cursor is closed as soon as the page is full, so the server is not asked
/// for the rest.
///
/// `opened` is handed the cursor's canceller as soon as there is one, because the caller's
/// Stop button has to reach a read that has not returned yet. The caller holds `conn.lane()`
/// across this, as it does for [`open_cursor`].
pub async fn read_page(
    conn: &Connection,
    req: &BrowseRequest,
    rows: u32,
    offset: u64,
    opened: impl FnOnce(Box<dyn CursorCancel>) + Send,
) -> DbResult<Page> {
    let wanted = rows as usize + 1;
    let pushed = conn.driver().capabilities().browse_skips_rows;
    let mut asked = req.clone();
    (asked.limit, asked.offset) = if pushed {
        (Some(rows.saturating_add(1)), Some(offset))
    } else {
        (None, None)
    };
    let statement = statement(conn, &asked);
    let mut skip = if pushed { 0 } else { offset };
    // No larger than what will be kept: a keyspace scan or a range read is paid for per row,
    // and a fetch sized for scrolling would read thousands of rows to show fifty.
    let batch_rows = usize::try_from(skip)
        .unwrap_or(usize::MAX)
        .saturating_add(wanted)
        .min(PAGE_BATCH_ROWS);
    let (mut cursor, cancel) = open_cursor(conn, &statement, batch_rows).await?;
    opened(cancel);
    let schema = cursor.schema();

    let mut batches: Vec<RecordBatch> = Vec::new();
    let mut kept = 0usize;
    let mut failure = None;
    while kept < wanted {
        match cursor.fetch().await {
            Ok(Some(batch)) => {
                let dropped = usize::try_from(skip)
                    .unwrap_or(usize::MAX)
                    .min(batch.num_rows());
                skip -= dropped as u64;
                let take = (batch.num_rows() - dropped).min(wanted - kept);
                if take > 0 {
                    batches.push(batch.slice(dropped, take));
                    kept += take;
                }
            }
            Ok(None) => break,
            Err(e) => {
                failure = Some(e);
                break;
            }
        }
    }
    // Closed on every path, a failed read included. A close that fails is not reported:
    // dropping the cursor, which happens as this returns, releases what `close` could not
    // (`Cursor::close`), and the rows already read are still the page.
    let _ = cursor.close().await;
    if let Some(e) = failure {
        return Err(e);
    }

    let more = kept == wanted;
    if more && let Some(last) = batches.pop() {
        // The probe row is not part of the page.
        if last.num_rows() > 1 {
            batches.push(last.slice(0, last.num_rows() - 1));
        }
    }
    Ok(Page {
        statement,
        schema,
        batches,
        more,
    })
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
            offset: None,
        }
    }

    fn ids(page: &Page) -> Vec<i64> {
        page.batches
            .iter()
            .flat_map(|b| {
                b.column(0)
                    .as_any()
                    .downcast_ref::<arrow::array::Int64Array>()
                    .unwrap()
                    .values()
                    .to_vec()
            })
            .collect()
    }

    #[test]
    fn a_request_without_keys_decodes_to_none() {
        let r = BrowseRequest::default();
        assert!(r.keys.is_empty());
        assert!(r.filter.is_none() && r.order.is_none() && r.limit.is_none());
        assert!(r.offset.is_none(), "not a page unless it says so");
    }

    /// The pages of a relation, read one statement each: they do not overlap, they leave
    /// nothing out, and each says truthfully whether another follows.
    #[tokio::test]
    async fn pages_are_cut_from_one_ordering_and_say_whether_another_follows() {
        let dir = tempfile::tempdir().unwrap();
        let conn = sqlite_with_rows(&dir, 120).await;
        let req = request(None, None, &["id"]);

        let first = read_page(&conn, &req, 50, 0, |_| {}).await.unwrap();
        assert_eq!(
            first.statement,
            "SELECT * FROM main.t ORDER BY id LIMIT 51 OFFSET 0"
        );
        assert_eq!(ids(&first), (1..=50).collect::<Vec<_>>());
        assert!(first.more);

        let second = read_page(&conn, &req, 50, 50, |_| {}).await.unwrap();
        assert_eq!(ids(&second), (51..=100).collect::<Vec<_>>());
        assert!(second.more);

        let last = read_page(&conn, &req, 50, 100, |_| {}).await.unwrap();
        assert_eq!(ids(&last), (101..=120).collect::<Vec<_>>());
        assert!(!last.more, "20 rows are a short page: nothing follows");

        let past = read_page(&conn, &req, 50, 400, |_| {}).await.unwrap();
        assert!(ids(&past).is_empty() && !past.more);
        assert_eq!(
            past.schema.fields().len(),
            2,
            "an empty page still has its columns"
        );
    }

    /// A page that ends exactly where the relation does has no next page: the probe row is
    /// what tells the two apart, and it is never handed back.
    #[tokio::test]
    async fn a_full_last_page_has_no_next() {
        let dir = tempfile::tempdir().unwrap();
        let conn = sqlite_with_rows(&dir, 100).await;
        let req = request(None, None, &["id"]);
        let second = read_page(&conn, &req, 50, 50, |_| {}).await.unwrap();
        assert_eq!(ids(&second).len(), 50);
        assert!(!second.more);
        let whole = read_page(&conn, &req, 1000, 0, |_| {}).await.unwrap();
        assert_eq!(ids(&whole).len(), 100);
        assert!(!whole.more);
    }

    /// The filter and the user's order are part of every page, not only the first.
    #[tokio::test]
    async fn a_page_keeps_the_filter_and_the_order() {
        let dir = tempfile::tempdir().unwrap();
        let conn = sqlite_with_rows(&dir, 30).await;
        let req = request(Some("id > 10"), Some("id DESC"), &[]);
        let page = read_page(&conn, &req, 5, 5, |_| {}).await.unwrap();
        assert_eq!(ids(&page), [25, 24, 23, 22, 21]);
        assert!(page.more);
    }

    /// The property the page read exists for, checked where it can be without a server: when
    /// it returns, the connection is free for a statement that needs the table to itself.
    #[tokio::test]
    async fn nothing_is_left_open_after_a_page() {
        let dir = tempfile::tempdir().unwrap();
        let conn = sqlite_with_rows(&dir, 20_000).await;
        let req = request(None, None, &["id"]);
        let conn = &conn;
        let drop_table = |table: &'static str| async move {
            let sql = format!("DROP TABLE {table}");
            let mut stream = conn.driver().query(&sql, 64).await?;
            while stream.next_batch().await?.is_some() {}
            DbResult::Ok(())
        };

        // The control, on a copy: a cursor opened and not read to its end holds up a DROP, and
        // the DROP goes through the moment the cursor is closed.
        run(conn, "CREATE TABLE c AS SELECT * FROM t").await;
        let copy = BrowseRequest {
            relation: "c".into(),
            ..request(None, None, &[])
        };
        let (mut held, _cancel) = open_cursor(conn, &statement(conn, &copy), 10)
            .await
            .unwrap();
        assert!(held.fetch().await.unwrap().is_some());
        let mut dropping = Box::pin(drop_table("c"));
        let early = tokio::time::timeout(Duration::from_secs(1), &mut dropping).await;
        assert!(
            early.is_err(),
            "the control failed: an open cursor did not hold up the DROP: {early:?}"
        );
        held.close().await.unwrap();
        dropping
            .await
            .expect("the DROP runs once the cursor is closed");

        let mut cancellers = 0;
        let page = read_page(conn, &req, 50, 0, |_| cancellers += 1)
            .await
            .unwrap();
        assert_eq!(
            cancellers, 1,
            "the canceller is handed out once the cursor exists"
        );
        assert!(
            page.more,
            "20000 rows: the page is nowhere near the end of the table"
        );
        tokio::time::timeout(Duration::from_secs(1), drop_table("t"))
            .await
            .expect("a page read holds nothing, so the DROP does not wait")
            .unwrap();
    }

    /// SQLite takes the statement a skip with no ceiling is written as (`LIMIT -1 OFFSET n`).
    #[tokio::test]
    async fn sqlite_runs_a_skip_with_no_ceiling() {
        let dir = tempfile::tempdir().unwrap();
        let conn = sqlite_with_rows(&dir, 25).await;
        let mut req = request(None, None, &["id"]);
        req.offset = Some(20);
        let sql = statement(&conn, &req);
        assert_eq!(sql, "SELECT * FROM main.t ORDER BY id LIMIT -1 OFFSET 20");
        let (mut cursor, _cancel) = open_cursor(&conn, &sql, 10).await.unwrap();
        assert_eq!(cursor.fetch().await.unwrap().unwrap().num_rows(), 5);
        cursor.close().await.unwrap();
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
