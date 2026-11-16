//! L2b-2: the sidebar is the tree of every saved connection. Folders hold connections; expanding
//! one connects it and shows its own tree; several are open at once; an object clicked under B
//! opens on B's session whichever tab is in front; the tab in front is revealed in the tree; the
//! filter finds an object under a collapsed group of an open connection.
mod ui_common;
use dbclient_desktop::app::NavState;
use dbclient_desktop::store::connections::{self, ConnectionFile, SavedConnection};
use slint::{ComponentHandle, Model};
use ui_common::*;

fn sqlite(name: &str, folder: &str, path: &std::path::Path) -> SavedConnection {
    SavedConnection {
        name: name.into(),
        folder: folder.into(),
        scheme: "sqlite".into(),
        path: path.to_string_lossy().into_owned(),
        ..SavedConnection::default()
    }
}

/// `(label, kind, depth, selected)` of every sidebar row, top to bottom.
fn rows(ui: &dbclient_desktop::app::AppWindow) -> Vec<(String, i32, i32, bool)> {
    ui.global::<NavState>()
        .get_rows()
        .iter()
        .map(|r| (r.label.to_string(), r.kind, r.depth, r.selected))
        .collect()
}

fn row_indices(ui: &dbclient_desktop::app::AppWindow, label: &str) -> Vec<i32> {
    rows(ui)
        .iter()
        .enumerate()
        .filter(|(_, r)| r.0 == label)
        .map(|(i, _)| i as i32)
        .collect()
}

fn selected(ui: &dbclient_desktop::app::AppWindow, label: &str) -> bool {
    rows(ui).iter().any(|r| r.0 == label && r.3)
}

#[test]
fn every_saved_connection_is_a_tree_and_clicks_land_on_their_own_session() {
    let h = Harness::init();
    let alpha_db = h.fixture_db();
    let beta_db = h.dir.path().join("beta.db");
    rusqlite::Connection::open(&beta_db)
        .unwrap()
        .execute_batch(
            "CREATE TABLE orders(id INTEGER PRIMARY KEY, ref TEXT);
             INSERT INTO orders VALUES (1,'B-100'),(2,'B-200');
             CREATE VIEW cheap_orders AS SELECT * FROM orders WHERE id < 2;",
        )
        .unwrap();
    let loose_db = h.dir.path().join("loose.db");
    rusqlite::Connection::open(&loose_db)
        .unwrap()
        .execute_batch("CREATE TABLE t(a INTEGER);")
        .unwrap();
    connections::save(
        &h.config_dir(),
        &ConnectionFile {
            connections: vec![
                sqlite("Alpha", "work/lab", &alpha_db),
                sqlite("Beta", "work/lab", &beta_db),
                sqlite("Loose", "", &loose_db),
            ],
            ..Default::default()
        },
    )
    .unwrap();
    let started = h.build();
    let ui = &started.ui;
    settle();

    // The tree lists every saved connection, the top level first, then each folder with its
    // members one level in; nothing is connected at launch, so nothing is open.
    assert_eq!(
        rows(ui)
            .iter()
            .map(|r| (r.0.as_str(), r.1, r.2))
            .collect::<Vec<_>>(),
        [
            ("Loose", 21, 0),
            ("work/lab", 20, 0),
            ("Alpha", 21, 1),
            ("Beta", 21, 1)
        ]
    );
    assert_eq!(sidebar_counts(ui), (0, 0));
    assert!(find(ui, "main").is_none());

    // Expanding connects, and the connection's own tree appears under it; a second one opens
    // beside it.
    let g = ui.global::<NavState>();
    g.invoke_row_toggled(side_row(ui, "Alpha"));
    pump_until("Alpha's tree", || count(ui, "main") == 1);
    g.invoke_row_toggled(side_row(ui, "Beta"));
    pump_until("Beta's tree beside Alpha's", || count(ui, "main") == 2);
    assert_eq!(sidebar_counts(ui).0, 2, "two connections open at once");
    let mains = row_indices(ui, "main");
    assert_eq!(mains.len(), 2);
    assert!(mains[0] < side_row(ui, "Beta") && side_row(ui, "Beta") < mains[1]);
    // Each tree is its connection's: Alpha has `items`, Beta has `orders`.
    for m in row_indices(ui, "main") {
        g.invoke_row_toggled(m);
    }
    pump_until("both schemas' tables", || {
        find(ui, "items").is_some() && find(ui, "orders").is_some()
    });

    // An object opens a tab on the session of the tree it was clicked in, not the one in front.
    click(ui, "items");
    pump_until("items' rows", || find(ui, "name row 1").is_some());
    assert!(
        labels(ui).iter().any(|l| l == "main @ Alpha"),
        "{:?}",
        labels(ui)
    );
    click(ui, "orders");
    pump_until("orders' rows", || find(ui, "ref row 1").is_some());
    assert_eq!(cell(ui, 1, "ref").as_deref(), Some("B-100"));
    assert!(
        labels(ui).iter().any(|l| l == "main @ Beta"),
        "the object opened on Beta's session while Alpha's tab was in front: {:?}",
        labels(ui)
    );
    assert_eq!(tab_titles(ui), ["items", "orders"]);
    assert_eq!(
        sidebar_counts(ui).0,
        2,
        "the tab in front does not decide what the sidebar shows"
    );

    // Selecting a tab highlights its object in the tree.
    assert!(selected(ui, "orders") && !selected(ui, "items"));
    click_tab(ui, "items");
    assert!(selected(ui, "items") && !selected(ui, "orders"));

    // The filter finds an object under a collapsed group of an open connection, and drops the
    // connection that has no match.
    assert!(
        find(ui, "cheap_orders").is_none(),
        "the Views group is closed"
    );
    type_into(ui, "Filter objects", "cheap");
    pump_until("the view under its collapsed group", || {
        find(ui, "cheap_orders").is_some()
    });
    assert!(
        rows(ui).iter().all(|r| r.0 != "Alpha" && r.0 != "Loose"),
        "connections with no match go: {:?}",
        rows(ui)
    );
    type_into(ui, "Filter objects", "");
    assert!(find(ui, "cheap_orders").is_none());
    assert!(rows(ui).iter().any(|r| r.0 == "Alpha"));
}
