//! Flow 6: save a connection with the form, "quit" (session written), start the app again with
//! the same config dir: the tab comes back not connected, and Connect works.
mod ui_common;
use slint::ComponentHandle;
use ui_common::*;

#[test]
fn saved_connection_and_session_restore() {
    let h = Harness::init();
    let db = h.fixture_db();

    // ---- first run: fill the form, Save --------------------------------------------------
    let started = h.build();
    let ui = &started.ui;
    settle();
    type_into(ui, "Name", "Fixture");
    choose(ui, "Kind", "SQLite");
    type_into(ui, "Path", db.to_str().unwrap());
    click(ui, "Save");
    pump_until("the saved connection in the list", || {
        labels(ui).iter().any(|l| l == "1 connection")
    });
    assert!(labels(ui).iter().any(|l| l == "Saved."), "{:?}", labels(ui));
    let saved = std::fs::read_to_string(h.config_dir().join("dbclient").join("connections.json"))
        .expect("connections.json written under the isolated config dir");
    assert!(saved.contains("Fixture"), "{saved}");
    assert!(saved.contains("fixture.db"), "{saved}");

    // Connect (the form's tab becomes Query 1), open a table (its own Object tab) and a second form
    // tab, then end the run the way `run` does once the loop is over.
    click(ui, "Connect");
    pump_until("the navigator", || find(ui, "main").is_some());
    click(ui, "main");
    pump_until("the table", || find(ui, "items").is_some());
    click(ui, "items");
    // A second form tab, on the saved connection's row: the tab in front at quit.
    click(ui, "New connection tab");
    click(ui, "Fixture");
    assert_eq!(
        tab_titles(ui),
        [
            query_tab("Fixture"),
            "items".to_owned(),
            "New Connection".to_owned()
        ],
        "a Query tab, an Object tab and a Form tab"
    );
    started.write_session();
    ui.hide().unwrap();
    drop(started);

    // ---- second run: same config dir, new app object --------------------------------------
    let started = h.build();
    let ui = &started.ui;
    settle();
    // The kinds and their order come back, the form tab in front, and nothing is connected.
    pump_until("the restored tabs", || {
        tab_titles(ui)
            == [
                query_tab("Fixture"),
                "items".to_owned(),
                "Fixture".to_owned(),
            ]
    });
    assert!(
        find(ui, "main").is_none(),
        "no navigator before anything is shown"
    );
    assert!(
        labels(ui)
            .iter()
            .any(|l| l.starts_with("Restored from your last session")),
        "{:?}",
        labels(ui)
    );
    assert_eq!(value(ui, "Name"), "Fixture");
    assert_eq!(value(ui, "Kind"), "SQLite");
    assert_eq!(value(ui, "Path"), db.to_str().unwrap());

    // The table's tab connects by itself when it is first shown (a saved connection with no
    // password asks for none) and shows its rows; the tab beside it shares that connection.
    click(ui, "items");
    pump_until("the restored Object tab to connect and load", || {
        find(ui, "name row 1").is_some()
    });
    assert!(find(ui, "main").is_some(), "its connection's tree is there");
    click(ui, &query_tab("Fixture"));
    assert!(find(ui, "SQL editor").is_some());

    // The form tab was never connected: Connect joins the open session instead of dialling
    // again, so it becomes the connection's next Query tab.
    click(ui, "Fixture");
    click(ui, "Connect");
    pump_until("the form's tab to become a Query tab", || {
        tab_titles(ui).last().map(String::as_str) == Some("Query 2 · Fixture")
    });
}
