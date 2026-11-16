//! V6 flow 4 (SQLite part): a relation's Rename / Empty / Drop from the navigator's context menu.
//! The menu is not drivable, so each test step invokes the callback its items call, with the
//! navigator row's index. PostgreSQL's database New / Drop is `ui_database_pg.rs`.
mod ui_common;
use dbclient_desktop::app::{AppWindow, DdlUi, NavState};
use slint::{ComponentHandle, Model};
use ui_common::*;

fn row_of(ui: &AppWindow, label: &str) -> i32 {
    ui.global::<NavState>()
        .get_rows()
        .iter()
        .position(|r| r.label == label)
        .unwrap_or_else(|| panic!("no navigator row {label:?}; {:?}", labels(ui))) as i32
}

fn tables(db: &std::path::Path) -> Vec<String> {
    rusqlite::Connection::open(db)
        .unwrap()
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
}

fn sheet_sql(ui: &AppWindow) -> String {
    pump_until_with(&|| format!("the sheet's SQL; {:?}", labels(ui)), || {
        find(ui, "SQL that will run").is_some() && !value(ui, "SQL that will run").is_empty()
    });
    value(ui, "SQL that will run")
}

#[test]
fn rename_empty_and_drop_a_relation() {
    let h = Harness::init();
    let db = h.fixture_db();
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TABLE r1(a INTEGER); CREATE TABLE e1(a INTEGER); INSERT INTO e1 VALUES (1),(2),(3);
             CREATE TABLE d1(a INTEGER);",
        )
        .unwrap();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    click(ui, "main");
    pump_until("the tables", || find(ui, "d1").is_some());
    let nav = ui.global::<NavState>();

    // Rename r1 -> r2.
    nav.invoke_rename_relation(row_of(ui, "r1"));
    pump_until("the name field", || find(ui, "New name").is_some());
    type_into(ui, "New name", "r2");
    let sql = sheet_sql(ui);
    assert!(sql.contains("RENAME TO") && sql.contains("r2"), "{sql}");
    click(ui, "Rename");
    pump_until_with(&|| format!("r2 listed; {:?}", labels(ui)), || {
        find(ui, "r2").is_some() && find(ui, "r1").is_none()
    });
    assert!(tables(&db).contains(&"r2".to_owned()) && !tables(&db).contains(&"r1".to_owned()));

    // Empty e1: SQLite has no TRUNCATE and the driver deliberately writes no substitute (see
    // crates/ddl/src/sqlite.rs): the sheet says so in place of the statement, Empty stays disabled,
    // and the rows are untouched. (Emptying for real is driven on PostgreSQL, ui_database_pg.rs.)
    nav.invoke_empty_relation(row_of(ui, "e1"));
    let sql = sheet_sql(ui);
    assert!(
        sql.starts_with("SQLite has no TRUNCATE") && sql.contains("DELETE FROM"),
        "{sql}"
    );
    assert!(!ui.global::<DdlUi>().get_can_apply());
    click(ui, "Cancel");
    assert!(find(ui, "SQL that will run").is_none());
    assert_eq!(
        rusqlite::Connection::open(&db)
            .unwrap()
            .query_row("SELECT count(*) FROM e1", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        3
    );

    // Drop d1.
    nav.invoke_drop_relation(row_of(ui, "d1"));
    let sql = sheet_sql(ui);
    assert!(sql.contains("DROP TABLE") && sql.contains("d1"), "{sql}");
    click(ui, "Drop");
    pump_until_with(&|| format!("d1 gone; {:?}", labels(ui)), || {
        find(ui, "d1").is_none()
    });
    assert!(!tables(&db).contains(&"d1".to_owned()));
    assert!(
        tables(&db).contains(&"items".to_owned()),
        "other tables untouched"
    );
}
