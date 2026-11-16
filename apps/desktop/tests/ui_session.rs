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

    // Connect, then end the run the way `run` does once the loop is over.
    click(ui, "Connect");
    pump_until("the navigator", || find(ui, "main").is_some());
    started.write_session();
    ui.hide().unwrap();
    drop(started);

    // ---- second run: same config dir, new app object --------------------------------------
    let started = h.build();
    let ui = &started.ui;
    settle();
    // Restored, and not connected: the tab is there with its form, the navigator is not.
    pump_until("the restored tab", || find(ui, "Close Fixture").is_some());
    assert!(find(ui, "main").is_none(), "no navigator before Connect");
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
    click(ui, "Connect");
    pump_until("the navigator after Connect", || find(ui, "main").is_some());
    click(ui, "main");
    pump_until("the table", || find(ui, "items").is_some());
}
