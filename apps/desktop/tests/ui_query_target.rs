//! L2c: a Query tab picks its connection and database. Rebinding from Shop to Archive runs the
//! same buffer text against the new connection, the title follows, the old connection stays open
//! (D7), and the picker is disabled while a statement runs.
mod ui_common;
use dbclient_desktop::store::connections::{self, ConnectionFile, SavedConnection};
use std::path::Path;
use ui_common::*;

const SLOW: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 60000000) SELECT count(*) FROM c";

fn saved(name: &str, db: &Path) -> SavedConnection {
    SavedConnection {
        name: name.into(),
        scheme: "sqlite".into(),
        path: db.to_string_lossy().into_owned(),
        ..SavedConnection::default()
    }
}

/// The second SQLite file: the same table name as the fixture, with a row only this one has.
pub fn archive_db(h: &Harness) -> std::path::PathBuf {
    let path = h.dir.path().join("archive.db");
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT, qty INTEGER);
             INSERT INTO items VALUES (1,'zucchini',7);",
        )
        .unwrap();
    path
}

#[test]
fn rebinding_a_query_tab_runs_the_same_text_on_the_new_connection() {
    let h = Harness::init();
    let shop = h.fixture_db();
    let archive = archive_db(&h);
    connections::save(
        &h.config_dir(),
        &ConnectionFile {
            connections: vec![saved("Shop", &shop), saved("Archive", &archive)],
            ..Default::default()
        },
    )
    .unwrap();
    let started = h.build();
    let ui = &started.ui;
    settle();

    conn_action(ui, "Shop", "new-query");
    pump_until("a Query tab on Shop", || {
        tab_titles(ui) == [query_tab("Shop")]
    });
    let sql = "SELECT name FROM items ORDER BY id";
    type_into(ui, "SQL editor", sql);
    click(ui, "Run");
    pump_until("Shop's first row", || cell(ui, 1, "name").is_some());
    assert_eq!(cell(ui, 1, "name").as_deref(), Some("apple"));
    wait_idle(ui);

    // The picker says where the tab is; SQLite's one database has no menu.
    assert_eq!(value(ui, "Query connection"), "Shop");
    assert_eq!(value(ui, "Query database"), "main");
    assert_eq!(
        get(ui, "Query database").accessible_enabled(),
        Some(false),
        "a kind with one database shows it without a menu"
    );

    // The menu lists every saved connection (not brokers); choosing Archive moves the tab.
    click(ui, "Query connection");
    assert!(find(ui, "Use connection Shop").is_some());
    assert!(find(ui, "Use connection Archive").is_some());
    click(ui, "Use connection Archive");
    pump_until_with(
        &|| format!("the tab to follow to Archive; {:?}", tab_titles(ui)),
        || tab_titles(ui) == [query_tab("Archive")],
    );
    assert_eq!(value(ui, "Query connection"), "Archive");
    assert_eq!(
        value(ui, "SQL editor"),
        sql,
        "the buffer stays across the move"
    );
    assert_eq!(
        cell(ui, 1, "name").as_deref(),
        Some("apple"),
        "so do the results, until the next run"
    );

    // The same text, run now, answers from Archive.
    click(ui, "Run");
    pump_until_with(&|| format!("Archive's row; {:?}", labels(ui)), || {
        cell(ui, 1, "name").as_deref() == Some("zucchini")
    });
    // D7: Shop's connection was left open, and shows in the sidebar.
    assert_eq!(sidebar_counts(ui).0, 2, "both connections are open");

    // While a statement runs the picker is disabled; Stop gives it back.
    type_into(ui, "SQL editor", SLOW);
    click(ui, "Run");
    pump_until("the statement to be running", || find(ui, "Stop").is_some());
    assert_eq!(
        get(ui, "Query connection").accessible_enabled(),
        Some(false)
    );
    click(ui, "Stop");
    pump_until("the run to be stopped", || find(ui, "Run").is_some());
    assert_eq!(get(ui, "Query connection").accessible_enabled(), Some(true));
}
