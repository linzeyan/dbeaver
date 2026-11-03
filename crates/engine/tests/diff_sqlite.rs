//! Schema diff over two SQLite files: one extra table, one changed column.

use dbengine::ops::diff::{self, Kind, Verdict};
use dbengine::{ConnectRequest, Connection};

async fn open(dir: &tempfile::TempDir, name: &str, statements: &[&str]) -> Connection {
    let path = dir.path().join(name);
    std::fs::File::create(&path).expect("an empty file");
    let conn = Connection::open(ConnectRequest {
        url: format!("sqlite://{}", path.display()),
        bastion: None,
        timeout: None,
    })
    .await
    .unwrap_or_else(|e| panic!("sqlite should open: {e}"));
    for sql in statements {
        let mut stream = conn.driver().query(sql, 100).await.expect(sql);
        while stream.next_batch().await.expect(sql).is_some() {}
    }
    conn
}

#[tokio::test]
async fn an_extra_table_and_a_changed_column_are_reported() {
    let dir = tempfile::tempdir().unwrap();
    let left = open(
        &dir,
        "left.db",
        &[
            "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT)",
            "CREATE TABLE extra (id INTEGER PRIMARY KEY, a TEXT, b TEXT)",
        ],
    )
    .await;
    let right = open(
        &dir,
        "right.db",
        &["CREATE TABLE users (id INTEGER PRIMARY KEY, name INTEGER)"],
    )
    .await;
    let schema = left.driver().schemas().await.unwrap();
    let ls = schema
        .first()
        .map(|s| s.name.clone())
        .unwrap_or_else(|| "main".into());
    let report = diff::compare(&left, &ls, &right, &ls).await.unwrap();

    let extra: Vec<_> = report
        .differences
        .iter()
        .filter(|d| d.table == "extra")
        .collect();
    assert_eq!(extra.len(), 1, "a one-sided relation is one row: {extra:?}");
    assert_eq!(extra[0].verdict, Verdict::OnlyLeft);
    assert_eq!(extra[0].kind, Kind::Relation);

    let changed: Vec<_> = report
        .differences
        .iter()
        .filter(|d| d.table == "users")
        .collect();
    assert_eq!(changed.len(), 1, "{changed:?}");
    assert_eq!(changed[0].verdict, Verdict::Changed);
    assert_eq!(changed[0].kind, Kind::Column);
    assert_eq!(changed[0].object, "name");
    assert_eq!(report.differences.len(), 2);
}

#[tokio::test]
async fn the_same_connection_on_both_sides_does_not_deadlock_and_agrees() {
    let dir = tempfile::tempdir().unwrap();
    let conn = open(&dir, "one.db", &["CREATE TABLE t (id INTEGER PRIMARY KEY)"]).await;
    let report = diff::compare(&conn, "main", &conn, "main").await.unwrap();
    assert!(report.differences.is_empty());
    assert_eq!(report.left_relations, 1);
}
