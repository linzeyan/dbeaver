//! V6 flow 1: the New Table sheet — name, three columns, preview SQL, apply, navigator, Structure.
mod ui_common;
use dbclient_desktop::app::DdlUi;
use slint::ComponentHandle;
use ui_common::*;

#[test]
fn create_table_through_the_sheet() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    // The Database > New Table… menu item calls exactly this callback (menus are not drivable).
    ui.global::<DdlUi>().invoke_new_table();
    pump_until_with(&|| format!("the sheet; labels {:?}", labels(ui)), || {
        find(ui, "Table name").is_some()
    });
    type_into(ui, "Table name", "people");
    // One column is offered; add two more.
    click(ui, "Add Column");
    click(ui, "Add Column");
    let names = all(ui, "Column name");
    assert_eq!(names.len(), 3, "{:?}", labels(ui));
    for (e, n) in names.iter().zip(["id", "name", "age"]) {
        e.set_accessible_value(n);
        settle();
    }
    let kinds = all(ui, "Column kind");
    assert_eq!(kinds.len(), 3);
    eprintln!(
        "kinds: {:?}",
        kinds
            .iter()
            .map(|k| k.accessible_value())
            .collect::<Vec<_>>()
    );
    // Types: id integer, name text, age integer (defaults are inspected via the preview).
    // Primary key on the first row; NOT NULL on the second (the "Null" box is checked by default).
    // Set each box to the wanted state whatever the default was.
    set_check(ui, "PK", 0, true);
    set_check(ui, "Null", 1, false);
    set_check(ui, "Null", 2, true);
    let types = [
        ("Column kind", 0, "Integer"),
        ("Column kind", 1, "Text"),
        ("Column kind", 2, "Integer"),
    ];
    for (_, i, want) in types {
        let k = &all(ui, "Column kind")[i];
        pick_kind(ui, k, want);
    }
    let sql = value(ui, "SQL that will run");
    eprintln!("preview:\n{sql}");
    assert!(sql.contains("CREATE TABLE"), "{sql}");
    assert!(sql.contains("people"), "{sql}");
    for c in ["id", "name", "age"] {
        assert!(sql.contains(c), "{sql}");
    }
    assert!(sql.contains("PRIMARY KEY"), "{sql}");
    assert!(sql.contains("NOT NULL"), "{sql}");
    click(ui, "Create");
    pump_until_with(
        &|| format!("the table in the navigator; labels {:?}", labels(ui)),
        || find(ui, "people").is_some(),
    );
    // The file really has it.
    let c = rusqlite::Connection::open(&db).unwrap();
    let cols: Vec<(String, i64, i64)> = c
        .prepare("SELECT name, \"notnull\", pk FROM pragma_table_info('people')")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(cols.len(), 3, "{cols:?}");
    assert_eq!(cols[0].2, 1, "{cols:?}");
    assert_eq!(cols[1].1, 1, "{cols:?}");
    // Structure shows the columns.
    click(ui, "people");
    click(ui, "Structure");
    pump_until_with(
        &|| format!("structure rows; labels {:?}", labels(ui)),
        || find(ui, "age").is_some() && find(ui, "name").is_some(),
    );
}
