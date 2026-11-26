//! A Structure menu action asked for while the pane is still reading its columns is refused with a
//! sentence. It used to panic (`RefCell already borrowed`): the refusal was said while the lookup of
//! the tab's session still held the state. The pane reads the relation again after every change it
//! applies, so a user who opens the next sheet right after an Alter lands in exactly this window.
mod ui_common;
use slint::ComponentHandle;
use ui_common::*;

#[test]
fn a_menu_action_while_the_columns_load_is_refused_not_a_crash() {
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
    // Not `click`: it runs the event loop, and the columns' answer needs the loop to arrive. Asking
    // in the same turn is the only way to be sure the pane is still loading.
    get(ui, "Structure").invoke_accessible_default_action();
    ui.global::<dbclient_desktop::app::StructureState>()
        .invoke_menu_action("new-index".into());
    pump_until_with(&|| format!("the refusal; {:?}", labels(ui)), || {
        labels(ui).iter().any(|l| l.contains("still loading"))
    });
    assert!(
        find(ui, "SQL that will run").is_none(),
        "no sheet opens on columns that are not there yet: {:?}",
        labels(ui)
    );
}
