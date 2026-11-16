//! L1 7a: the primary key shows its badge (it was an emoji, which the software renderer cannot
//! draw and some machines have no font for), and an INTEGER PRIMARY KEY is not "Nullable: yes".
mod ui_common;
use ui_common::*;

#[test]
fn the_primary_key_column_shows_a_badge_and_is_not_nullable() {
    let h = Harness::init();
    let db = h.fixture_db();
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("CREATE TABLE orders(id INTEGER PRIMARY KEY, total REAL);")
        .unwrap();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    click(ui, "main");
    pump_until("orders listed", || find(ui, "orders").is_some());
    click(ui, "orders");
    click(ui, "Structure");
    pump_until_with(&|| format!("the columns; {:?}", labels(ui)), || {
        find(ui, "total").is_some()
    });
    // The badge trails the name in the same cell: "id  PK".
    assert!(
        labels(ui).iter().any(|l| l == "id  PK"),
        "no badge on id: {:?}",
        labels(ui)
    );
    assert!(
        !labels(ui).iter().any(|l| l == "total  PK"),
        "total is not a key"
    );
    use slint::{ComponentHandle, Model};
    let g = ui.global::<dbclient_desktop::app::StructureState>();
    let sections = g.get_sections();
    let columns = sections.iter().find(|s| s.id == "columns").unwrap();
    let id = columns
        .rows
        .iter()
        .find(|r| r.iter().any(|c| c == "id"))
        .unwrap();
    let id: Vec<String> = id.iter().map(|c| c.to_string()).collect();
    assert_eq!(id[3], "no", "an INTEGER PRIMARY KEY is the rowid: {id:?}");
}
