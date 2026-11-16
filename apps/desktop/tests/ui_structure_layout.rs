//! V7 finding 1: the Columns table starts at the same left edge as the Indexes and Foreign Keys
//! tables under it (a key-badge column used to push it right by 28 px).
mod ui_common;
use ui_common::*;

#[test]
fn every_structure_table_starts_at_the_same_left_edge() {
    let h = Harness::init();
    let db = h.fixture_db();
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TABLE orders(id INTEGER PRIMARY KEY, item_id INTEGER REFERENCES items(id), total REAL);
             CREATE INDEX orders_total ON orders(total);",
        )
        .unwrap();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    click(ui, "main");
    pump_until("orders listed", || find(ui, "orders").is_some());
    click(ui, "orders");
    click(ui, "Structure");
    pump_until_with(&|| format!("the tables; {:?}", labels(ui)), || {
        texts(ui, "Name").len() >= 3
    });
    let xs: Vec<f32> = texts(ui, "Name")
        .iter()
        .map(|e| e.absolute_position().x)
        .collect();
    assert!(
        xs.windows(2).all(|w| (w[0] - w[1]).abs() < 0.5),
        "Name columns start at {xs:?}"
    );
}
