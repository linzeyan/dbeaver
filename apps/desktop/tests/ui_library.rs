//! L3 (D5): the SQL library is a panel on the window's right edge, shared by every tab. It stays
//! open across tab switches and on the empty state, and inserting from it while an Object tab is
//! in front opens a Query tab on the entry's connection (or none, when that is gone).
mod ui_common;
use slint::platform::Key;
use ui_common::*;

const SQL: &str = "SELECT name FROM items WHERE qty = 3";
const ORPHAN: &str = "SELECT 'from a deleted connection'";

#[test]
fn the_library_is_shared_by_every_tab_and_inserts_into_a_new_query_tab() {
    let h = Harness::init();
    let db = h.fixture_db();
    // An entry of a connection that no longer exists: its id names nothing saved.
    let dir = h.config_dir().join("dbclient");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("history.json"),
        format!(
            r#"{{"version":1,"entries":[{{"statement":"{ORPHAN}","origin":"typed","scheme":"sqlite","connectionLabel":"Gone","connection":"7b1f6c0e-0000-4000-8000-000000000000","startedAt":1000,"ms":2,"rows":1,"error":null}}]}}"#
        ),
    )
    .unwrap();
    let started = h.build();
    let ui = &started.ui;
    settle();

    // The empty state: no tab at all, and the panel opens all the same.
    assert!(ui.get_show_empty());
    chord(ui, &[Key::Control, Key::Shift], "H");
    assert!(
        find(ui, "SQL Library").is_some(),
        "the panel opens on the empty state: {:?}",
        labels(ui)
    );
    assert!(
        listed(ui, ORPHAN),
        "entries of every connection are listed, saved or not: {:?}",
        labels(ui)
    );

    // A saved connection, so its history entries carry an id the panel can open a tab on.
    open_new_form(ui);
    type_into(ui, "Name", "Fixture");
    choose(ui, "Kind", "SQLite");
    type_into(ui, "Path", db.to_str().unwrap());
    click(ui, "Save");
    pump_until("the saved connection", || listed(ui, "Fixture"));
    click(ui, "Connect");
    pump_until("the navigator", || find(ui, "main").is_some());
    assert!(
        find(ui, "SQL Library").is_some(),
        "still open on the Query tab"
    );
    run_in_query_tab(ui, SQL, "Run");
    pump_until("the result", || find(ui, "name row 2").is_some());
    pump_until_with(&|| format!("the entry; {:?}", labels(ui)), || {
        listed(ui, SQL)
    });

    // An Object tab in front: the panel is still there, and a double-click on an entry (its default
    // action) opens a Query tab on the entry's own connection, holding the SQL.
    open_content(ui, "items", "apple");
    assert!(
        find(ui, "SQL editor").is_none(),
        "an Object tab is in front"
    );
    assert!(find(ui, "SQL Library").is_some(), "{:?}", labels(ui));
    let before = tab_titles(ui);
    click(ui, SQL);
    pump_until_with(&|| format!("the new tab; {:?}", tab_titles(ui)), || {
        tab_titles(ui).len() == before.len() + 1
    });
    assert_eq!(
        tab_titles(ui).last().map(String::as_str),
        Some("Query 2 · Fixture"),
        "a Query tab on the entry's connection"
    );
    assert_eq!(value(ui, "SQL editor"), SQL);
    assert!(
        find(ui, "SQL Library").is_some(),
        "the panel stays while the tab changes"
    );

    // In a Query tab the SQL goes to the caret of that tab instead of opening another one.
    let tabs = tab_titles(ui).len();
    type_into(ui, "SQL editor", "");
    click(ui, SQL);
    assert_eq!(value(ui, "SQL editor"), SQL);
    assert_eq!(tab_titles(ui).len(), tabs, "no new tab from a Query tab");

    // An entry whose connection is gone opens a Query tab with no connection, SQL in place.
    click_tab(ui, "items");
    let before = tab_titles(ui);
    click(ui, ORPHAN);
    pump_until_with(&|| format!("the unbound tab; {:?}", tab_titles(ui)), || {
        tab_titles(ui).len() == before.len() + 1
    });
    let last = tab_titles(ui).last().cloned().unwrap();
    assert!(
        !last.contains('·'),
        "no connection is named on a tab that has none: {last:?}"
    );
    assert_eq!(value(ui, "SQL editor"), ORPHAN);
}
