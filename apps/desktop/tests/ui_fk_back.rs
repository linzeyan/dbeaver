//! V3 item 2: follow a foreign key from a cell, then Back (⌘[) returns to the previous relation
//! with its order and selected row; ⌘] goes forward again.
mod ui_common;
use slint::platform::Key;
use ui_common::*;

#[test]
fn fk_jump_then_back_restores_the_relation_and_selection() {
    let h = Harness::init();
    let db = h.dir.path().join("fk.db");
    {
        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute_batch(
            "CREATE TABLE parent(id INTEGER PRIMARY KEY, title TEXT);
             CREATE TABLE kid(id INTEGER PRIMARY KEY, label TEXT, parent_id INTEGER REFERENCES parent(id));
             INSERT INTO parent VALUES (10,'ten'),(20,'twenty'),(30,'thirty');
             INSERT INTO kid VALUES (1,'delta',20),(2,'alpha',30),(3,'charlie',10),(4,'bravo',20),(5,'echo',30);",
        )
        .unwrap();
    }
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    open_content(ui, "kid", "label row 1");
    wait_rows(ui, 5);

    // Sort by label (the header click), then select row 3 of that order.
    click(ui, "label");
    pump_until("sorted by label", || {
        column(ui, "label") == ["alpha", "bravo", "charlie", "delta", "echo"]
    });
    let before = column(ui, "label");
    click(ui, "label row 3"); // charlie, parent_id 10
    assert_eq!(cell(ui, 3, "parent_id").as_deref(), Some("10"));

    // Follow the key: the context menu's first FK entry is the twelfth item (11 fixed ones).
    right_click(ui, &get(ui, "parent_id row 3"));
    assert!(
        find(ui, "Go to Row in parent").is_some(),
        "no FK entry in the cell menu: {:?}",
        labels(ui)
    );
    for _ in 0..12 {
        press(ui, Key::DownArrow);
    }
    press(ui, Key::Return);
    pump_until("the parent relation with one row", || {
        column(ui, "title") == ["ten"]
    });
    assert!(find(ui, "label row 1").is_none(), "still showing kid");

    // ⌘[ : back to kid, in the same order, with row 3 selected (record view shows the selection).
    chord(ui, &[Key::Control], "[");
    pump_until("kid again after ⌘[", || column(ui, "label") == before);
    chord(ui, &[Key::Meta, Key::Control], "r");
    let ls = labels(ui);
    assert!(
        ls.iter().any(|l| l == "Row 3 of 5"),
        "Back should restore the selected row 3: {ls:?}"
    );
    chord(ui, &[Key::Meta, Key::Control], "r");

    // ⌘] : forward again to the parent row.
    chord(ui, &[Key::Control], "]");
    pump_until("parent again after ⌘]", || column(ui, "title") == ["ten"]);
}
