//! Row edits end to end on a SQLite file: statements written by `ops::edit::statements`, run
//! through `driver().query`, read back. And manual-commit mode with a rollback.

use dbconn::{EditedCell, RowDelete, RowEdits, RowInsert, RowUpdate};
use dbengine::ops::edit;
use dbengine::{ConnectRequest, Connection};

async fn open(dir: &tempfile::TempDir) -> Connection {
    let path = dir.path().join("edit.db");
    std::fs::File::create(&path).expect("an empty file");
    let conn = Connection::open(ConnectRequest {
        url: format!("sqlite://{}", path.display()),
        bastion: None,
        timeout: None,
    })
    .await
    .unwrap_or_else(|e| panic!("sqlite should open: {e}"));
    run(
        &conn,
        "CREATE TABLE t (id INTEGER PRIMARY KEY, name TEXT, note TEXT)",
    )
    .await;
    run(
        &conn,
        "INSERT INTO t VALUES (1,'one','a'),(2,'two','b'),(3,'three','c')",
    )
    .await;
    conn
}

async fn run(conn: &Connection, sql: &str) {
    let mut stream = conn.driver().query(sql, 100).await.expect(sql);
    while stream.next_batch().await.expect(sql).is_some() {}
}

async fn names(conn: &Connection) -> Vec<String> {
    let mut stream = conn
        .driver()
        .query(
            "SELECT id || ':' || COALESCE(name, '<null>') FROM t ORDER BY id",
            100,
        )
        .await
        .expect("select");
    let mut out = Vec::new();
    while let Some(batch) = stream.next_batch().await.expect("batch") {
        let col = arrow::array::cast::AsArray::as_string::<i32>(batch.column(0));
        for i in 0..batch.num_rows() {
            out.push(col.value(i).to_string());
        }
    }
    out
}

fn cell(column: &str, value: Option<&str>) -> EditedCell {
    EditedCell {
        column: column.into(),
        value: value.map(String::from),
    }
}

#[tokio::test]
async fn an_update_an_insert_and_a_delete_are_written_run_and_read_back() {
    let dir = tempfile::tempdir().unwrap();
    let conn = open(&dir).await;
    let edits = RowEdits {
        schema: "main".into(),
        relation: "t".into(),
        updates: vec![RowUpdate {
            key: vec![cell("id", Some("1"))],
            set: vec![cell("name", Some("uno")), cell("note", None)],
        }],
        inserts: vec![RowInsert {
            set: vec![cell("id", Some("4")), cell("name", Some("four"))],
        }],
        deletes: vec![RowDelete {
            key: vec![cell("id", Some("2"))],
        }],
    };
    let statements = edit::statements(&conn, &edits).await.expect("statements");
    assert_eq!(statements.len(), 3, "{statements:?}");
    assert!(statements[0].starts_with("UPDATE"), "{statements:?}");
    assert!(statements[1].starts_with("INSERT"), "{statements:?}");
    assert!(statements[2].starts_with("DELETE"), "{statements:?}");
    for s in &statements {
        run(&conn, s).await;
    }
    assert_eq!(
        names(&conn).await,
        ["1:uno", "3:three", "4:four"],
        "update applied, row 2 deleted, row 4 inserted"
    );
}

#[tokio::test]
async fn a_row_with_no_key_is_refused_with_a_sentence() {
    let dir = tempfile::tempdir().unwrap();
    let conn = open(&dir).await;
    run(&conn, "CREATE TABLE loose (a TEXT)").await;
    let edits = RowEdits {
        schema: "main".into(),
        relation: "loose".into(),
        updates: vec![RowUpdate {
            key: vec![cell("a", Some("x"))],
            set: vec![cell("a", Some("y"))],
        }],
        inserts: vec![],
        deletes: vec![],
    };
    let err = edit::statements(&conn, &edits).await.unwrap_err();
    assert!(!err.to_string().is_empty());
}

#[tokio::test]
async fn manual_commit_rollback_takes_the_insert_back() {
    let dir = tempfile::tempdir().unwrap();
    let conn = open(&dir).await;
    let driver = conn.driver().clone();
    assert!(conn.session().state(driver.as_ref()).transactional);
    conn.session()
        .set_autocommit(driver.as_ref(), false)
        .expect("manual commit");
    conn.session()
        .before_statement(driver.as_ref())
        .await
        .expect("begin");
    assert!(conn.session().state(driver.as_ref()).open);
    run(&conn, "INSERT INTO t VALUES (9, 'nine', 'z')").await;
    assert!(names(&conn).await.contains(&"9:nine".to_string()));
    // Changing mode with the transaction open is refused with the session's sentence.
    let refused = conn
        .session()
        .set_autocommit(driver.as_ref(), true)
        .unwrap_err();
    assert!(
        refused.to_string().contains("commit or roll back"),
        "{refused}"
    );
    conn.session()
        .rollback(driver.as_ref())
        .await
        .expect("rollback");
    assert!(!conn.session().state(driver.as_ref()).open);
    assert!(
        !names(&conn).await.contains(&"9:nine".to_string()),
        "the insert was rolled back"
    );
}

#[tokio::test]
async fn manual_commit_commit_keeps_the_insert() {
    let dir = tempfile::tempdir().unwrap();
    let conn = open(&dir).await;
    let driver = conn.driver().clone();
    conn.session()
        .set_autocommit(driver.as_ref(), false)
        .unwrap();
    conn.session()
        .before_statement(driver.as_ref())
        .await
        .unwrap();
    run(&conn, "INSERT INTO t VALUES (9, 'nine', 'z')").await;
    conn.session().commit(driver.as_ref()).await.unwrap();
    assert!(names(&conn).await.contains(&"9:nine".to_string()));
}
