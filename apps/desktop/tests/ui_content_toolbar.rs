//! L1 changes 1-3: the ORDER BY field is the one truth for the order (a header click writes into
//! it, typing in it re-sorts), the row-number gutter is not data, the footer says what produced
//! the page.
mod ui_common;
use ui_common::*;

#[test]
fn order_by_field_gutter_and_footer() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    open_content(ui, "items", "name row 1");
    wait_rows(ui, 5);
    assert_eq!(
        column(ui, "name"),
        ["apple", "banana", "cherry", "date", "elder"]
    );

    // The gutter numbers the rows but is not a cell: the grid has 5 rows x 3 columns, no more.
    assert_eq!(
        grid(ui).len(),
        15,
        "the gutter must not be data: {:?}",
        grid(ui).keys()
    );

    // The footer: counts and the statement.
    assert!(status(ui).contains("5 rows"), "{:?}", status(ui));
    assert!(
        labels(ui)
            .iter()
            .any(|l| l.starts_with("SELECT") && l.contains("items")),
        "the footer names the statement: {:?}",
        labels(ui)
    );

    // A header click writes into ORDER BY ...
    click(ui, "name");
    wait_rows(ui, 5);
    assert_eq!(value(ui, "ORDER BY"), "name ASC");
    // ... and typing in it sorts by it (free text, several keys).
    type_into(ui, "ORDER BY", "qty DESC, name");
    submit(ui, "ORDER BY");
    wait_rows(ui, 5);
    assert_eq!(
        column(ui, "name"),
        ["cherry", "apple", "banana", "date", "elder"]
    );
    // A typed ORDER BY keyword is tolerated.
    type_into(ui, "ORDER BY", "ORDER BY id DESC");
    submit(ui, "ORDER BY");
    wait_rows(ui, 5);
    assert_eq!(
        column(ui, "name"),
        ["elder", "date", "cherry", "banana", "apple"]
    );
    // A bad order shows the database's own message and keeps the field for correction.
    type_into(ui, "ORDER BY", "nope");
    submit(ui, "ORDER BY");
    pump_until_with(&|| format!("an error; {:?}", labels(ui)), || {
        labels(ui).iter().any(|l| l.contains("nope"))
    });
    assert_eq!(value(ui, "ORDER BY"), "nope");
}
