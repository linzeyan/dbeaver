//! Flow 3: sorting by a column header.
mod ui_common;
use ui_common::*;

#[test]
fn sort_by_a_column_header() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    open_content(ui, "items", "name row 1");
    wait_rows(ui, 5);
    assert_eq!(cell(ui, 1, "name").as_deref(), Some("apple"));

    // First click: ascending. The header shows the arrow and the first row is the smallest qty.
    click(ui, "qty");
    pump_until("ascending order", || {
        cell(ui, 1, "name").as_deref() == Some("elder")
    });
    wait_rows(ui, 5);
    assert_eq!(column(ui, "qty"), ["1", "3", "3", "5", "8"]);
    assert!(
        !all(ui, "Sorted ascending").is_empty(),
        "the sorted header shows the ascending arrow"
    );

    // Second click: descending.
    click(ui, "qty");
    pump_until("descending order", || {
        cell(ui, 1, "name").as_deref() == Some("cherry")
    });
    wait_rows(ui, 5);
    assert_eq!(column(ui, "qty"), ["8", "5", "3", "3", "1"]);
    assert!(
        !all(ui, "Sorted descending").is_empty(),
        "the sorted header shows the descending arrow"
    );

    // Sorting by another column replaces the first.
    click(ui, "name");
    pump_until("name ascending", || {
        cell(ui, 1, "name").as_deref() == Some("apple")
    });
    wait_rows(ui, 5);
    assert_eq!(
        column(ui, "name"),
        ["apple", "banana", "cherry", "date", "elder"]
    );
}
