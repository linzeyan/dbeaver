//! V6 flow 10: History and Favorites panel — save as favorite, rename, scheme filter, insert at
//! the caret.
mod ui_common;
use dbclient_desktop::app::QueryUi;
use slint::ComponentHandle;
use slint::platform::Key;
use ui_common::*;

#[test]
fn history_and_favorites_panel() {
    let h = Harness::init();
    let db = h.fixture_db();
    // A favorite saved for another scheme must not be listed for a SQLite connection.
    let dir = h.config_dir().join("dbclient");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("favorites.json"),
        r#"{"version":1,"favorites":[{"id":"pg1","name":"pg only","scheme":"postgres","text":"SELECT now()"}]}"#,
    )
    .unwrap();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    run_in_query_tab(ui, "SELECT name FROM items WHERE qty = 3", "Run");
    pump_until("the result", || find(ui, "name row 2").is_some());
    run_in_query_tab(ui, "SELECT count(*) FROM items", "Run");
    pump_until("the second result", || find(ui, "count(*) row 1").is_some());

    // ⇧⌘H opens the panel; History lists both runs, newest first, and filters.
    chord(ui, &[Key::Control, Key::Shift], "H");
    assert!(ui.global::<QueryUi>().get_history_open());
    pump_until_with(&|| format!("history rows; {:?}", labels(ui)), || {
        find(ui, "SELECT count(*) FROM items").is_some()
            && find(ui, "SELECT name FROM items WHERE qty = 3").is_some()
    });
    type_into(ui, "Filter history", "qty = 3");
    // (The footer under the result also quotes the last statement, as plain text.)
    pump_until_with(&|| format!("filtered; {:?}", labels(ui)), || {
        !listed(ui, "SELECT count(*) FROM items")
    });
    assert!(find(ui, "SELECT name FROM items WHERE qty = 3").is_some());

    // Insert at the caret: the entry's own action (a double-click calls the same callback).
    type_into(ui, "SQL editor", "");
    click(ui, "SELECT name FROM items WHERE qty = 3");
    assert_eq!(
        value(ui, "SQL editor"),
        "SELECT name FROM items WHERE qty = 3"
    );

    // Favorites: only this scheme's.
    click(ui, "Favorites");
    assert!(find(ui, "pg only").is_none(), "{:?}", labels(ui));
    assert!(
        labels(ui).iter().any(|l| l == "Saved for sqlite"),
        "{:?}",
        labels(ui)
    );
    click(ui, "Save as Favorite…");
    pump_until("the name field", || find(ui, "Favorite name").is_some());
    type_into(ui, "Favorite name", "three-stock");
    submit(ui, "Favorite name");
    pump_until_with(&|| format!("the favorite; {:?}", labels(ui)), || {
        find(ui, "three-stock").is_some()
    });
    let saved = std::fs::read_to_string(dir.join("favorites.json")).unwrap();
    assert!(
        saved.contains("three-stock") && saved.contains("\"scheme\": \"sqlite\"")
            || saved.contains("\"scheme\":\"sqlite\""),
        "{saved}"
    );
    assert!(
        saved.contains("pg only"),
        "the other scheme's favorite is kept: {saved}"
    );

    // Rename.
    click(ui, "Rename");
    pump_until("the name field", || find(ui, "Favorite name").is_some());
    type_into(ui, "Favorite name", "qty three");
    submit(ui, "Favorite name");
    pump_until_with(&|| format!("renamed; {:?}", labels(ui)), || {
        find(ui, "qty three").is_some() && find(ui, "three-stock").is_none()
    });

    // Insert the favorite at the caret (appended after what is there).
    type_into(ui, "SQL editor", "");
    click(ui, "qty three");
    assert_eq!(
        value(ui, "SQL editor"),
        "SELECT name FROM items WHERE qty = 3"
    );
}
