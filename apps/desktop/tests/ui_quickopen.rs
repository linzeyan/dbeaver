//! V6 flow 8: Quick Open (⇧⌘O) — type part of a name, Return opens it.
mod ui_common;
use slint::platform::Key;
use ui_common::*;

#[test]
fn quick_open_opens_the_typed_table() {
    let h = Harness::init();
    let db = h.fixture_db();
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("CREATE TABLE orders(order_id INTEGER PRIMARY KEY, total REAL);")
        .unwrap();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    click(ui, "main");
    pump_until("both tables listed", || {
        find(ui, "items").is_some() && find(ui, "orders").is_some()
    });

    chord(ui, &[Key::Control, Key::Shift], "O");
    pump_until_with(&|| format!("the palette; {:?}", labels(ui)), || {
        find(ui, "Quick Open").is_some()
    });
    type_into(ui, "Quick Open", "ord");
    pump_until_with(&|| format!("the match; {:?}", labels(ui)), || {
        // The navigator has an "orders" row too: the palette's is the Button.
        all(ui, "orders")
            .iter()
            .any(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Button))
    });
    assert!(
        labels(ui).iter().any(|l| l.starts_with("1 item")),
        "exactly one hit for 'ord': {:?}",
        labels(ui)
    );
    // The bundled font has no ⏎ or ⎋ (they drew blank and as ⟲), so the hints are words.
    let footer = labels(ui)
        .into_iter()
        .find(|l| l.starts_with("1 item"))
        .unwrap();
    assert!(
        footer.contains("Enter open") && footer.contains("Esc close"),
        "{footer}"
    );
    press(ui, Key::Return);
    assert!(
        find(ui, "Quick Open").is_none(),
        "Return closes the palette"
    );
    // The table it named is now the one the tab shows: its own columns.
    pump_until_with(&|| format!("orders' structure; {:?}", labels(ui)), || {
        find(ui, "order_id").is_some() && find(ui, "total").is_some()
    });
    assert!(find(ui, "qty").is_none(), "{:?}", labels(ui));
}
