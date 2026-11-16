//! L2b-2 / D4: with no tab open the content area is the empty state: New Connection, New Query
//! (always available; on the selected connection when there is one) and the saved connections. Closing the last tab
//! brings it back, and its New Connection opens a form.
mod ui_common;
use dbclient_desktop::app::NavState;
use dbclient_desktop::store::connections::{self, ConnectionFile, SavedConnection};
use slint::{ComponentHandle, Model};
use ui_common::*;

#[test]
fn the_empty_state_starts_the_window_and_returns_when_the_last_tab_closes() {
    let h = Harness::init();
    let db = h.fixture_db();
    connections::save(
        &h.config_dir(),
        &ConnectionFile {
            connections: vec![SavedConnection {
                name: "Solo".into(),
                scheme: "sqlite".into(),
                path: db.to_string_lossy().into_owned(),
                ..SavedConnection::default()
            }],
            ..Default::default()
        },
    )
    .unwrap();
    let started = h.build();
    let ui = &started.ui;
    settle();

    // Launch with nothing to restore: no tab, no form, the empty state with its two buttons and
    // the saved connection.
    assert!(tab_titles(ui).is_empty());
    assert_eq!(
        ui.get_status_left().as_str(),
        "",
        "the status bar says nothing about a connection while no tab is open"
    );
    assert!(find(ui, "Kind").is_none(), "not a New Connection tab");
    assert!(find(ui, "New Connection").is_some());
    assert_eq!(
        get(ui, "New Query").accessible_enabled(),
        Some(true),
        "New Query needs no connection: a Query tab may start with an empty picker"
    );
    assert!(find(ui, "Open Solo").is_some());

    // With the connection selected, New Query connects it and opens its first Query tab on it.
    click(ui, "Solo");
    click(ui, "New Query");
    pump_until("a Query tab on Solo", || {
        tab_titles(ui) == [query_tab("Solo")]
    });
    assert_eq!(sidebar_counts(ui).0, 1);

    // Closing the last tab is allowed and shows the empty state again, with the connection still
    // open in the sidebar; its New Connection opens a blank form.
    click(ui, &format!("Close {}", query_tab("Solo")));
    assert!(tab_titles(ui).is_empty());
    assert!(find(ui, "SQL editor").is_none());
    assert_eq!(sidebar_counts(ui).0, 1);
    assert!(ui.global::<NavState>().get_rows().row_count() > 1);
    click(ui, "New Connection");
    pump_until("the form", || find(ui, "Kind").is_some());
    assert_eq!(tab_titles(ui), ["New Connection"]);
}
