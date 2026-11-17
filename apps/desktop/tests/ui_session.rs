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
    open_new_form(ui);
    type_into(ui, "Name", "Fixture");
    choose(ui, "Kind", "SQLite");
    type_into(ui, "Path", db.to_str().unwrap());
    click(ui, "Save");
    // Save updates the sidebar, and the form's tab is titled with the name it now has.
    pump_until("the saved connection in the sidebar", || {
        listed(ui, "Fixture")
    });
    assert_eq!(tab_titles(ui), ["Fixture"]);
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
    // A second form tab, on the saved connection (Edit in its row's menu): the tab in front at
    // quit. Its title is the connection's name, not "New Connection" as it used to stay.
    conn_action(ui, "Fixture", "edit");
    assert_eq!(
        tab_titles(ui),
        [
            query_tab("Fixture"),
            "items".to_owned(),
            "Fixture".to_owned()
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

    // Nothing dials by being shown (spec §13: nobody has looked at the screen yet). The table's
    // tab says so and offers Connect; pressing it dials (a saved connection with no password asks
    // for none), and the tab loads as usual.
    click(ui, "items");
    settle();
    assert!(
        labels(ui)
            .iter()
            .any(|l| l.starts_with("Restored from your last session. Press Connect")),
        "{:?}",
        labels(ui)
    );
    assert!(
        find(ui, "name row 1").is_none() && find(ui, "main").is_none(),
        "shown, not connected"
    );
    assert_eq!(sidebar_counts(ui).0, 0, "no connection is open yet");
    click(ui, "Connect");
    pump_until("the restored Object tab to connect and load", || {
        find(ui, "name row 1").is_some()
    });
    assert!(find(ui, "main").is_some(), "its connection's tree is there");
    // The tab beside it shares that connection: no second press.
    click(ui, &query_tab("Fixture"));
    assert!(find(ui, "SQL editor").is_some());
    assert!(
        find(ui, "Connect").is_none(),
        "one Connect served both tabs of the session"
    );
    assert_eq!(
        sidebar_counts(ui).0,
        1,
        "the restored tab's connection now shows as connected, and expanded"
    );

    // The form tab was never connected: Connect joins the open session instead of dialling
    // again, so it becomes the connection's next Query tab.
    click_tab(ui, "Fixture");
    click(ui, "Connect");
    pump_until("the form's tab to become a Query tab", || {
        tab_titles(ui).last().map(String::as_str) == Some("Query 2 · Fixture")
    });
}
