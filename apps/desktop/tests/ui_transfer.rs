//! V6 flow 6: DB-to-DB transfer, SQLite file to SQLite file, through the sheet.
mod ui_common;
use dbclient_desktop::app::TransferUi;
use slint::ComponentHandle;
use ui_common::*;

#[test]
fn transfer_sqlite_to_sqlite() {
    let h = Harness::init();
    let left = h.fixture_db();
    let right = h.dir.path().join("right.db");
    rusqlite::Connection::open(&right)
        .unwrap()
        .execute_batch("CREATE TABLE items_copy(id INTEGER PRIMARY KEY, name TEXT, qty INTEGER);")
        .unwrap();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &left);
    open_content(ui, "items", "name row 1");
    wait_rows(ui, 5);
    click(ui, "New connection tab");
    quick_connect_sqlite(ui, &right);
    // The source is the Object tab of the table opened on the first connection.
    click(ui, "items");
    pump_until("the source tab's grid", || find(ui, "name row 1").is_some());

    let g = ui.global::<TransferUi>();
    assert!(g.get_can_transfer());
    g.invoke_transfer();
    pump_until_with(&|| format!("the transfer sheet; {:?}", labels(ui)), || {
        find(ui, "Target table").is_some()
    });
    assert_eq!(value(ui, "Target connection"), right.to_str().unwrap());
    type_into(ui, "Target table", "items_copy");
    click(ui, "Transfer");
    pump_until_with(&|| format!("the notice; {:?}", labels(ui)), || {
        labels(ui)
            .iter()
            .any(|l| l.starts_with("Transferred 5 rows into items_copy"))
    });
    let c = rusqlite::Connection::open(&right).unwrap();
    let rows: Vec<(i64, String, i64)> = c
        .prepare("SELECT id, name, qty FROM items_copy ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[1], (2, "banana".to_owned(), 3));
}
