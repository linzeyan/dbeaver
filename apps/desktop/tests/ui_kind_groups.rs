//! L1 change 6: a schema's relations sit under Tables n / Views n; Tables is open, Views closed,
//! the filter opens the group that holds a match, and a view is no longer drawn as a table.
mod ui_common;
use ui_common::*;

#[test]
fn tables_and_views_are_groups() {
    let h = Harness::init();
    let db = h.fixture_db();
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("CREATE VIEW cheap_items AS SELECT * FROM items WHERE qty < 4;")
        .unwrap();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    click(ui, "main");
    pump_until("Tables", || find(ui, "Tables").is_some());
    assert!(find(ui, "Views").is_some());
    assert!(find(ui, "items").is_some(), "Tables is open by default");
    assert!(
        find(ui, "cheap_items").is_none(),
        "Views is closed by default"
    );

    click(ui, "Views");
    assert!(find(ui, "cheap_items").is_some());
    click(ui, "Views");
    assert!(find(ui, "cheap_items").is_none());

    // The filter opens the group that holds the match, without remembering it.
    type_into(ui, "Filter objects", "cheap");
    pump_until("the view under a filter", || {
        find(ui, "cheap_items").is_some()
    });
    assert!(find(ui, "items").is_none(), "only the match is drawn");
    type_into(ui, "Filter objects", "");
    pump_until("the view closed again", || {
        find(ui, "cheap_items").is_none()
    });

    // Tables can be closed too.
    click(ui, "Tables");
    assert!(find(ui, "items").is_none());
    click(ui, "Tables");
    assert!(find(ui, "items").is_some());
}
