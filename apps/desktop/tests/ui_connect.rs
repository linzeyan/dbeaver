//! Flow 1: Quick connect to a SQLite file; the navigator shows the table; opening it shows the
//! fixture's rows.
mod ui_common;
use ui_common::*;

#[test]
fn quick_connect_then_open_a_table() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();

    // The window opens on the empty state (no tab, no form); New Connection opens the blank form,
    // found by its labels, read through a property.
    assert!(
        find(ui, "Kind").is_none(),
        "no form before one is asked for"
    );
    open_new_form(ui);
    assert!(find(ui, "New connection").is_some());
    assert_eq!(
        value(ui, "Kind"),
        "PostgreSQL",
        "the form starts on the first kind"
    );
    assert_eq!(value(ui, "Host"), "");

    quick_connect_sqlite(ui, &db);
    // Connecting turned the form's tab into the first Query tab of the connection, titled with the
    // connection's name (the file); the navigator shows the schema, then the table.
    assert!(
        find(
            ui,
            &format!("Close {}", query_tab(&db.display().to_string()))
        )
        .is_some()
    );
    click(ui, "main");
    pump_until("the table in the navigator", || find(ui, "items").is_some());
    assert_eq!(
        find(ui, "items").unwrap().accessible_role(),
        Some(i_slint_backend_testing::AccessibleRole::ListItem)
    );

    open_content(ui, "items", "name row 1");
    // The table opened in a tab of its own, beside the Query tab.
    assert_eq!(
        tab_titles(ui),
        [query_tab(&db.display().to_string()), "items".to_owned()]
    );
    wait_rows(ui, 5);
    assert_eq!(cell(ui, 1, "id").as_deref(), Some("1"));
    assert_eq!(cell(ui, 1, "name").as_deref(), Some("apple"));
    assert_eq!(cell(ui, 5, "name").as_deref(), Some("elder"));
    assert!(status(ui).contains("5 rows"), "status: {:?}", status(ui));
}
