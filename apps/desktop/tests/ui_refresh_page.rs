//! F5: Refresh reads the page on screen again, and only a bar that asks for other rows goes back
//! to the first page. Its own file: the Slint window is one per process.
mod ui_common;
use ui_common::*;

/// `big(id, name)`: 120 rows, so the second page of 50 has a page on either side of it.
fn fixture(h: &Harness) -> std::path::PathBuf {
    let path = h.dir.path().join("refresh.db");
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute_batch(
        "CREATE TABLE big(id INTEGER PRIMARY KEY, name TEXT);
         WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 120)
         INSERT INTO big SELECT x, printf('n%03d', x) FROM n;",
    )
    .unwrap();
    path
}

#[test]
fn refresh_reads_the_page_on_screen_again_unless_the_bar_asks_for_other_rows() {
    let h = Harness::init();
    let db = fixture(&h);
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    open_content(ui, "big", "id row 1");
    wait_page(ui, "Rows 1–50");
    click(ui, "Next page");
    wait_page(ui, "Rows 51–100");

    // A row changed by someone else shows after Refresh, and the grid is still on its page:
    // going back to the first page would take the user away from the row they are watching.
    // (Nothing of the app's is open on the table between pages, so the write does not wait.)
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute("UPDATE big SET name = 'fresh' WHERE id = 51", [])
        .unwrap();
    // The Content toolbar's Refresh; the sidebar has a button of the same name for the tree.
    click(ui, "Reload rows");
    pump_until_with(&|| format!("the changed row; {:?}", labels(ui)), || {
        cell(ui, 51, "name").as_deref() == Some("fresh")
    });
    assert!(
        page_counts(ui).starts_with("Rows 51–100 · "),
        "{}",
        page_counts(ui)
    );
    assert_eq!(value(ui, "Page"), "2");

    // A filter typed and not yet applied: Refresh applies it as Return would, and those are
    // other rows — page 2 of them would not be the rows on screen, so they start at page 1.
    type_into(ui, "Custom WHERE", "id > 10");
    click(ui, "Reload rows");
    pump_until_with(&|| format!("the filtered rows; {:?}", labels(ui)), || {
        cell(ui, 1, "id").as_deref() == Some("11")
    });
    wait_page(ui, "Rows 1–50");
    assert_eq!(value(ui, "Page"), "1");
}
