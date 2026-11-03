//! Moving rows between a connection and a file, or between two connections.
//!
//! Moved out of the C ABI's function bodies so the C ABI and the Rust front ends write the
//! same files. Everything here that takes a cursor is synchronous and drives the fetches
//! with [`crate::runtime`], as `db_export` always did: call it from a thread that is not a
//! runtime worker (`tokio::task::spawn_blocking`), never from inside an `async` block.

use crate::Connection;
use dbconn::{Cursor, CursorCancel, DbError, DbResult};
use dbsql::Dialect;
pub use dbtransfer::{ColumnMapping, Format, Step};
use dbtransfer::{Import, ImportStopper, Stopper, Transfer};
use std::path::Path;
use std::sync::Arc;

/// Trims `batch` to what `remaining` still allows, or ends the export.
///
/// `None` once the limit is spent, which stops the iterator without another round trip. The
/// batch that crosses the limit is sliced rather than dropped, because a limit that rounds
/// down to the batch size is not the number the caller was shown.
pub fn take_up_to(
    batch: arrow::array::RecordBatch,
    remaining: &mut Option<u64>,
) -> Option<arrow::array::RecordBatch> {
    let Some(left) = remaining else {
        return Some(batch);
    };
    if *left == 0 {
        return None;
    }
    let rows = batch.num_rows() as u64;
    if rows <= *left {
        *left -= rows;
        return Some(batch);
    }
    let wanted = *left as usize;
    *left = 0;
    Some(batch.slice(0, wanted))
}

/// Writes every row `cursor` yields to the file at `path`, creating it first so an
/// unwritable location is reported before a query's worth of rows is fetched.
///
/// `progress` is told the running row count after every batch and answers whether to go on;
/// `false` ends the export as a cancelled failure. The driver's error is kept
/// whole rather than folded into the `ArrowError` that stops the writer, because
/// `ArrowError` has nowhere to put `cancelled`. A failed or stopped export removes its
/// partial file: one that stops mid-result looks exactly like a complete one.
fn drain<F>(
    cursor: &mut dyn Cursor,
    path: &Path,
    row_limit: Option<u64>,
    progress: &mut dyn FnMut(u64) -> bool,
    write: F,
) -> DbResult<u64>
where
    F: FnOnce(
        &mut dyn Iterator<Item = Result<arrow::array::RecordBatch, arrow::error::ArrowError>>,
        std::io::BufWriter<std::fs::File>,
    ) -> Result<u64, arrow::error::ArrowError>,
{
    let file = std::fs::File::create(path).map_err(|e| DbError::new(e.to_string()))?;
    let writer = std::io::BufWriter::new(file);
    let mut failure: Option<DbError> = None;
    let mut remaining = row_limit;
    let mut seen = 0u64;
    let rows = {
        let mut batches = std::iter::from_fn(|| match crate::runtime().block_on(cursor.fetch()) {
            Ok(Some(batch)) => {
                let batch = take_up_to(batch, &mut remaining)?;
                seen += batch.num_rows() as u64;
                if !progress(seen) {
                    // The caller said stop: surfaced as a cancelled failure so the partial
                    // file is removed, exactly as when the cursor itself was cancelled.
                    let stopped = DbError::new("stopped").as_cancelled(true);
                    failure = Some(stopped);
                    return Some(Err(arrow::error::ArrowError::ComputeError(
                        "stopped".into(),
                    )));
                }
                Some(Ok(batch))
            }
            Ok(None) => None,
            Err(e) => {
                let message = e.to_string();
                failure = Some(e);
                Some(Err(arrow::error::ArrowError::ComputeError(message)))
            }
        });
        write(&mut batches, writer)
    };
    match rows {
        Ok(n) => Ok(n),
        Err(e) => {
            let _ = std::fs::remove_file(path);
            Err(failure.unwrap_or_else(|| DbError::new(e.to_string())))
        }
    }
}

/// Drains `cursor` into `path` as `format`. `row_limit` of `None` writes every row.
pub fn export(
    cursor: &mut dyn Cursor,
    format: Format,
    path: &Path,
    row_limit: Option<u64>,
    progress: &mut dyn FnMut(u64) -> bool,
) -> DbResult<u64> {
    drain(cursor, path, row_limit, progress, |batches, writer| {
        dbtransfer::export(batches, format, writer)
    })
}

/// Drains `cursor` into `path` as `INSERT` statements for `table`.
///
/// Fails without a dialect: a script in the wrong spelling is not a lesser version of the
/// right one, it is one that runs somewhere it should not.
pub fn export_sql(
    cursor: &mut dyn Cursor,
    dialect: Option<&'static Dialect>,
    table: &str,
    path: &Path,
    row_limit: Option<u64>,
    progress: &mut dyn FnMut(u64) -> bool,
) -> DbResult<u64> {
    let dialect =
        dialect.ok_or_else(|| DbError::new("this build has no dialect for this database"))?;
    let table = table.to_string();
    drain(cursor, path, row_limit, progress, |batches, writer| {
        dbtransfer::export_sql(batches, dialect, table, writer)
    })
}

/// What the file calls its own columns.
pub fn file_columns(path: &Path, format: Format) -> DbResult<Vec<String>> {
    dbtransfer::file_columns(path, format)
}

/// The `CREATE TABLE` for a table that would hold the file, named `table` as given.
pub fn create_table_sql(
    conn: &Connection,
    format: Format,
    path: &Path,
    table: &str,
) -> DbResult<String> {
    let columns = dbtransfer::infer_schema(path, format)?;
    render_create_table(conn, table, &columns)
}

/// The `CREATE TABLE` for an already inferred schema, so a sheet that edits only the name
/// need not read the file again on every keystroke.
pub fn render_create_table(
    conn: &Connection,
    table: &str,
    schema: &arrow::datatypes::Schema,
) -> DbResult<String> {
    let dialect = conn
        .dialect()
        .ok_or_else(|| DbError::new("this build does not write DDL for this database"))?;
    dbddl::create_table(dialect, table, schema)
}

/// The schema of the file's first records, for [`render_create_table`].
pub fn infer_schema(path: &Path, format: Format) -> DbResult<arrow::datatypes::SchemaRef> {
    dbtransfer::infer_schema(path, format)
}

/// Opens an import into `table` on `target`. Everything that can fail before a row moves
/// fails here: a missing file, a missing table, a mapping naming no column.
pub async fn import_start(
    target: &Connection,
    format: Format,
    path: &Path,
    table: &str,
    mapping: Option<ColumnMapping>,
) -> DbResult<(Import, ImportStopper)> {
    let dialect = target
        .dialect()
        .ok_or_else(|| DbError::new("this build has no dialect for this database"))?;
    let import = Import::open(
        path,
        format,
        target.driver().clone(),
        dialect,
        table.to_string(),
        mapping,
    )
    .await?;
    let stopper = import.stopper();
    Ok((import, stopper))
}

/// Starts moving a source cursor's rows into `table` on `target`. The dialect is the
/// target's, because the statements are written for the database they are sent to.
///
/// The caller keeps the source cursor and passes it to each `Transfer::step`;
/// `source_cancel` is its canceller, so the returned stopper reaches both ends.
pub fn transfer_start(
    target: &Connection,
    table: &str,
    source_cancel: Arc<dyn CursorCancel>,
) -> DbResult<(Transfer, Stopper)> {
    let dialect = target
        .dialect()
        .ok_or_else(|| DbError::new("this build has no dialect for this database"))?;
    let moving = Transfer::new(target.driver().clone(), dialect, table.to_string());
    let stopper = moving.stopper(source_cancel);
    Ok((moving, stopper))
}

/// Which table column (by position in `table_columns`) each column of the file feeds, matched
/// by name.
///
/// Case-insensitively, and each table column at most once: a file with `id` and `ID` in it
/// has a second column that is a question, and a question is what an unmapped row asks.
/// Not by position — position is right exactly when the file came out of this application.
/// This is `AppModel.mappingByName` of the Swift client.
pub fn mapping_indices(file_columns: &[String], table_columns: &[String]) -> Vec<Option<usize>> {
    let lowered: Vec<String> = table_columns.iter().map(|t| t.to_lowercase()).collect();
    let mut used = vec![false; table_columns.len()];
    file_columns
        .iter()
        .map(|column| {
            let column = column.to_lowercase();
            let at = (0..lowered.len()).find(|&i| !used[i] && lowered[i] == column)?;
            used[at] = true;
            Some(at)
        })
        .collect()
}

/// [`mapping_indices`] as the names the core's `ColumnMapping` takes, in the table's spelling.
pub fn mapping_by_name(file_columns: &[String], table_columns: &[String]) -> ColumnMapping {
    mapping_indices(file_columns, table_columns)
        .into_iter()
        .map(|at| at.map(|i| table_columns[i].clone()))
        .collect()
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

    async fn open(dir: &tempfile::TempDir, name: &str) -> Connection {
        let path = dir.path().join(name);
        std::fs::File::create(&path).unwrap();
        Connection::open(ConnectRequest {
            url: format!("sqlite://{}", path.display()),
            bastion: None,
            timeout: Some(Duration::from_secs(10)),
        })
        .await
        .unwrap()
    }

    const MAKE: &str = "CREATE TABLE t (id INTEGER PRIMARY KEY, v TEXT)";

    async fn with_rows(dir: &tempfile::TempDir, name: &str, rows: usize) -> Connection {
        let conn = open(dir, name).await;
        run(&conn, MAKE).await;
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

    async fn count(conn: &Connection) -> i64 {
        dbconn::scalar_text(conn.driver().as_ref(), "SELECT count(*) FROM t")
            .await
            .unwrap()
            .parse()
            .unwrap()
    }

    /// Blocking helpers must run off the runtime's workers, as the desktop does.
    async fn exported(conn: &Connection, path: std::path::PathBuf, batch: usize) -> u64 {
        let mut cursor = conn
            .driver()
            .cursor("SELECT * FROM t", batch)
            .await
            .unwrap();
        tokio::task::spawn_blocking(move || {
            export(cursor.as_mut(), Format::Csv, &path, None, &mut |_| true)
        })
        .await
        .unwrap()
        .unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_csv_export_then_import_round_trips_a_thousand_rows() {
        let dir = tempfile::tempdir().unwrap();
        let source = with_rows(&dir, "a.db", 1000).await;
        let file = dir.path().join("t.csv");
        assert_eq!(exported(&source, file.clone(), 128).await, 1000);
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(text.lines().count(), 1001, "a header and 1,000 rows");

        let copy = open(&dir, "b.db").await;
        run(&copy, MAKE).await;
        let columns = file_columns(&file, Format::Csv).unwrap();
        let mapping = mapping_by_name(&columns, &["id".to_string(), "v".to_string()]);
        let (mut import, _stop) = import_start(&copy, Format::Csv, &file, "t", Some(mapping))
            .await
            .unwrap();
        loop {
            match import.step().await.unwrap() {
                Step::Moved(_) => {}
                Step::Done(n) => {
                    assert_eq!(n, 1000);
                    break;
                }
                Step::Stopped(_) => panic!("nobody stopped it"),
            }
        }
        assert_eq!(count(&copy).await, 1000);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_export_reports_progress_and_honours_a_row_limit() {
        let dir = tempfile::tempdir().unwrap();
        let source = with_rows(&dir, "a.db", 300).await;
        let mut cursor = source
            .driver()
            .cursor("SELECT * FROM t", 100)
            .await
            .unwrap();
        let path = dir.path().join("t.jsonl");
        let mut seen = Vec::new();
        let n = tokio::task::spawn_blocking(move || {
            let n = export(
                cursor.as_mut(),
                Format::JsonLines,
                &path,
                Some(250),
                &mut |n| {
                    seen.push(n);
                    true
                },
            );
            (n, seen)
        })
        .await
        .unwrap();
        assert_eq!(n.0.unwrap(), 250);
        assert_eq!(n.1.last(), Some(&250));
        assert!(n.1.len() >= 2, "progress arrives per batch: {:?}", n.1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_sql_export_needs_a_dialect_and_names_the_table() {
        let dir = tempfile::tempdir().unwrap();
        let source = with_rows(&dir, "a.db", 5).await;
        let path = dir.path().join("t.sql");
        let mut cursor = source
            .driver()
            .cursor("SELECT * FROM t", 100)
            .await
            .unwrap();
        let dialect = source.dialect();
        let p = path.clone();
        let rows = tokio::task::spawn_blocking(move || {
            export_sql(cursor.as_mut(), dialect, "copy_of_t", &p, None, &mut |_| {
                true
            })
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!(rows, 5);
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("copy_of_t")
        );

        let mut cursor = source
            .driver()
            .cursor("SELECT * FROM t", 100)
            .await
            .unwrap();
        let none = tokio::task::spawn_blocking(move || {
            export_sql(cursor.as_mut(), None, "x", &path, None, &mut |_| true)
        })
        .await
        .unwrap();
        assert!(none.is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_transfer_between_files_moves_every_row() {
        let dir = tempfile::tempdir().unwrap();
        let source = with_rows(&dir, "a.db", 1000).await;
        let target = open(&dir, "b.db").await;
        run(&target, MAKE).await;
        let mut cursor = source
            .driver()
            .cursor("SELECT * FROM t", 100)
            .await
            .unwrap();
        let cancel: Arc<dyn CursorCancel> = Arc::from(cursor.canceller());
        let (mut moving, _stop) = transfer_start(&target, "t", cancel).unwrap();
        loop {
            match moving.step(cursor.as_mut()).await.unwrap() {
                Step::Moved(_) => {}
                Step::Done(n) => {
                    assert_eq!(n, 1000);
                    break;
                }
                Step::Stopped(_) => panic!("nobody stopped it"),
            }
        }
        assert_eq!(count(&source).await, count(&target).await);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn stopping_after_the_first_step_leaves_fewer_rows_and_says_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let source = with_rows(&dir, "a.db", 1000).await;
        let target = open(&dir, "b.db").await;
        run(&target, MAKE).await;
        let mut cursor = source
            .driver()
            .cursor("SELECT * FROM t", 100)
            .await
            .unwrap();
        let cancel: Arc<dyn CursorCancel> = Arc::from(cursor.canceller());
        let (mut moving, stopper) = transfer_start(&target, "t", cancel).unwrap();
        assert!(matches!(
            moving.step(cursor.as_mut()).await.unwrap(),
            Step::Moved(_)
        ));
        // Delivered is not stopped; whether either end has anything to interrupt is
        // beside the point — the flag is what the next step reads.
        let _ = stopper.stop().await;
        assert!(matches!(
            moving.step(cursor.as_mut()).await.unwrap(),
            Step::Stopped(_)
        ));
        let rows = count(&target).await;
        assert!(rows > 0 && rows < 1000, "rows already written stay: {rows}");
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn mapping_by_name_ignores_case_and_keeps_the_tables_spelling() {
        let got = mapping_by_name(&names(&["ID", "Name", "extra"]), &names(&["id", "name"]));
        assert_eq!(got, vec![Some("id".into()), Some("name".into()), None]);
    }

    #[test]
    fn mapping_indices_keep_case_variants_of_one_table_apart() {
        let got = mapping_indices(&names(&["ID", "id"]), &names(&["id", "ID"]));
        assert_eq!(got, vec![Some(0), Some(1)]);
    }

    #[test]
    fn mapping_by_name_uses_each_table_column_once() {
        let got = mapping_by_name(&names(&["id", "ID", "x"]), &names(&["id", "x"]));
        assert_eq!(got, vec![Some("id".into()), None, Some("x".into())]);
    }
}
