//! V3 item 1: grid shortcuts — ⌘F / ⌘G find, ⌥⌘V value pane, ⌃⌘R record view.
mod ui_common;
use slint::platform::Key;
use ui_common::*;

#[test]
fn grid_shortcuts_find_value_pane_record_view() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    open_content(ui, "items", "name row 1");
    wait_rows(ui, 5);

    // Focus the grid by clicking a cell.
    pointer_click(ui, &get(ui, "name row 2"));

    // ⌘F opens the find bar.
    assert!(find(ui, "Find").is_none(), "find bar should start closed");
    chord(ui, &[Key::Control], "f");
    assert!(
        find(ui, "Find").is_some(),
        "⌘F did not open the find bar: {:?}",
        labels(ui)
    );
    type_into(ui, "Find", "date");
    submit(ui, "Find");
    assert!(
        labels(ui).iter().any(|l| l == "row 4 · name"),
        "searching `date` should land on row 4: {:?}",
        labels(ui)
    );
    // ⌘G steps to the next hit: `e` is in apple, cherry, date, elder.
    type_into(ui, "Find", "e");
    submit(ui, "Find");
    let hit = |ui: &dbclient_desktop::app::AppWindow| {
        labels(ui)
            .into_iter()
            .find(|l| l.starts_with("row ") && l.contains(" · "))
            .unwrap_or_default()
    };
    let first = hit(ui);
    assert!(!first.is_empty(), "no hit shown for `e`");
    chord(ui, &[Key::Control], "g");
    let second = hit(ui);
    assert!(
        !second.is_empty() && second != first,
        "⌘G did not move on: {first:?} -> {second:?}"
    );
    chord(ui, &[Key::Control, Key::Shift], "G");
    assert_eq!(hit(ui), first, "⇧⌘G goes back");
    click(ui, "Close find");
    assert!(find(ui, "Find").is_none(), "Close find should hide the bar");

    // ⌥⌘V toggles the value pane.
    assert!(
        find(ui, "Value").is_none(),
        "value pane should start closed"
    );
    chord(ui, &[Key::Control, Key::Alt], "v");
    assert!(
        find(ui, "Value").is_some(),
        "⌥⌘V did not open the value pane: {:?}",
        labels(ui)
    );
    chord(ui, &[Key::Control, Key::Alt], "v");
    assert!(find(ui, "Value").is_none(), "⌥⌘V again should close it");

    // ⌃⌘R toggles record view; it shows the selected row.
    click(ui, "name row 3");
    chord(ui, &[Key::Meta, Key::Control], "r");
    let ls = labels(ui);
    assert!(
        ls.iter().any(|l| l == "Row 3 of 5"),
        "⌃⌘R did not open the record view on row 3: {ls:?}"
    );
    assert!(
        ls.iter().any(|l| l == "cherry"),
        "record shows the row's values: {ls:?}"
    );
    chord(ui, &[Key::Meta, Key::Control], "r");
    assert!(
        !labels(ui).iter().any(|l| l == "Row 3 of 5"),
        "second ⌃⌘R closes it"
    );
}
