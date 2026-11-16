//! V6 flow 2: Add / Rename / Edit type / Drop column from the Structure tab, each through its
//! sheet; preview SQL; the table afterwards (SQLite rebuild path).
mod ui_common;
use dbclient_desktop::app::{AppWindow, StructureState};
use slint::ComponentHandle;
use ui_common::*;

fn table_info(path: &std::path::Path) -> Vec<(String, String)> {
    let c = rusqlite::Connection::open(path).unwrap();
    c.prepare("SELECT name, type FROM pragma_table_info('items')")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
}

fn rows(path: &std::path::Path) -> Vec<(i64, String, i64)> {
    let c = rusqlite::Connection::open(path).unwrap();
    c.prepare("SELECT id, name, qty FROM items ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect()
}

fn open_sheet(ui: &AppWindow, action: &str, first_label: &str) {
    ui.global::<StructureState>()
        .invoke_menu_action(action.into());
    pump_until_with(
        &|| format!("the {action} sheet; labels {:?}", labels(ui)),
        || find(ui, first_label).is_some() && find(ui, "SQL that will run").is_some(),
    );
}

fn select_column(ui: &AppWindow, row: i32) {
    ui.global::<StructureState>().invoke_row_clicked(0, row);
    settle();
}

#[test]
fn column_sheets() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    click(ui, "main");
    pump_until("items", || find(ui, "items").is_some());
    click(ui, "items");
    click(ui, "Structure");
    pump_until_with(&|| format!("structure; {:?}", labels(ui)), || {
        find(ui, "qty").is_some()
    });

    // Add.
    open_sheet(ui, "add-column", "Column name");
    type_into(ui, "Column name", "note");
    let sql = value(ui, "SQL that will run");
    eprintln!("add preview: {sql}");
    assert!(sql.contains("ADD COLUMN") && sql.contains("note"), "{sql}");
    click(ui, "Add");
    pump_until_with(&|| format!("note listed; {:?}", labels(ui)), || {
        find(ui, "note").is_some()
    });
    assert!(
        table_info(&db).iter().any(|c| c.0 == "note"),
        "{:?}",
        table_info(&db)
    );

    // Rename (note is the 4th column, row 3).
    select_column(ui, 3);
    open_sheet(ui, "rename-column", "New column name");
    type_into(ui, "New column name", "memo");
    let sql = value(ui, "SQL that will run");
    eprintln!("rename preview: {sql}");
    assert!(sql.contains("RENAME") && sql.contains("memo"), "{sql}");
    click(ui, "Rename");
    pump_until_with(&|| format!("memo listed; {:?}", labels(ui)), || {
        find(ui, "memo").is_some()
    });
    assert!(table_info(&db).iter().any(|c| c.0 == "memo"));

    // Edit type: SQLite's ALTER TABLE cannot change a column's type, and the driver says so
    // (`alters_columns` false, crates/ddl/src/sqlite.rs): no sheet opens, the status line explains,
    // and the table is untouched. (The sheet itself is driven on PostgreSQL in ui_ddl_pg.rs.)
    select_column(ui, 2);
    let before = table_info(&db);
    ui.global::<StructureState>()
        .invoke_menu_action("edit-column".into());
    pump_until_with(&|| format!("the refusal; {:?}", labels(ui)), || {
        find(ui, "This connection does not make that change.").is_some()
    });
    assert!(find(ui, "SQL that will run").is_none(), "no sheet opens");
    assert_eq!(table_info(&db), before);

    // Drop memo.
    select_column(ui, 3);
    open_sheet(ui, "drop-column", "SQL that will run");
    // The sheet opens first and the statement is written asynchronously: wait for the preview.
    pump_until_with(&|| format!("the drop preview; {:?}", labels(ui)), || {
        !value(ui, "SQL that will run").is_empty()
    });
    let sql = value(ui, "SQL that will run");
    eprintln!("drop preview: {sql}");
    assert!(sql.contains("DROP COLUMN") && sql.contains("memo"), "{sql}");
    click(ui, "Drop");
    pump_until_with(&|| format!("memo gone; {:?}", labels(ui)), || {
        !table_info(&db).iter().any(|c| c.0 == "memo")
    });
    pump_until_with(
        &|| format!("memo gone from structure; {:?}", labels(ui)),
        || find(ui, "memo").is_none(),
    );
    assert_eq!(rows(&db).len(), 5);
    assert_eq!(rows(&db)[0].1, "apple");
}
