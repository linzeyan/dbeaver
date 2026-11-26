//! F5: the Content tab reads one page per statement, and the pager in the grid's footer is how the
//! other rows are reached. Its own file: the Slint window is one per process.
mod ui_common;
use ui_common::*;

/// `big(id, name)`: 120 rows, which is two full pages of 50 and a last one of 20. `name` runs
/// against `id`, so a sort by it is visibly another order.
fn fixture(h: &Harness) -> std::path::PathBuf {
    let path = h.dir.path().join("pages.db");
    let c = rusqlite::Connection::open(&path).unwrap();
    c.execute_batch(
        "CREATE TABLE big(id INTEGER PRIMARY KEY, name TEXT);
         WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 120)
         INSERT INTO big SELECT x, printf('n%03d', 121 - x) FROM n;",
    )
    .unwrap();
    path
}

#[test]
fn the_pager_reaches_every_page_and_only_reads_the_one_asked_for() {
    let h = Harness::init();
    let db = fixture(&h);
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);

    // A table opens on its first 50 rows, and says that there are more.
    open_content(ui, "big", "id row 1");
    wait_page(ui, "Rows 1–50");
    assert_eq!(cell(ui, 1, "id").as_deref(), Some("1"));
    assert_eq!(value(ui, "Page"), "1");
    assert!(enabled(ui, "Next page"));
    assert!(!enabled(ui, "First page") && !enabled(ui, "Previous page"));

    // Next: the following 50, shown from their first row.
    click(ui, "Next page");
    wait_page(ui, "Rows 51–100");
    // The grid numbers its rows as the footer does: by their place in the table, not on the page.
    assert_eq!(cell(ui, 51, "id").as_deref(), Some("51"));
    assert_eq!(cell(ui, 1, "id"), None, "page 2 has no row 1");
    assert_eq!(value(ui, "Page"), "2");
    assert!(enabled(ui, "Next page") && enabled(ui, "Previous page"));
    // The find bar and the record view name a row to the user too, and mean the same one. Row 53
    // is the third on this page; its name is the only `n068`.
    pointer_click(ui, &get(ui, "name row 52"));
    chord(ui, &[slint::platform::Key::Control], "f");
    type_into(ui, "Find", "n068");
    submit(ui, "Find");
    assert!(
        labels(ui).iter().any(|l| l == "row 53 · name"),
        "the hit is named by its place in the table: {:?}",
        labels(ui)
    );
    click(ui, "Close find");
    chord(
        ui,
        &[slint::platform::Key::Meta, slint::platform::Key::Control],
        "r",
    );
    assert!(
        labels(ui).iter().any(|l| l == "Row 53"),
        "the record view on a later page says which row, and counts nothing: {:?}",
        labels(ui)
    );
    chord(
        ui,
        &[slint::platform::Key::Meta, slint::platform::Key::Control],
        "r",
    );

    // A page number and Return: the last page is short and has nothing after it.
    type_into(ui, "Page", "3");
    submit(ui, "Page");
    wait_page(ui, "Rows 101–120");
    assert_eq!(cell(ui, 101, "id").as_deref(), Some("101"));
    assert!(!enabled(ui, "Next page"));

    // Past the end: an empty grid that says which page has nothing, and the way back still works.
    type_into(ui, "Page", "9");
    submit(ui, "Page");
    pump_until_with(&|| format!("the empty page; {:?}", labels(ui)), || {
        find(ui, "No rows on page 9").is_some()
    });
    assert_eq!(value(ui, "Page"), "9");
    assert!(!enabled(ui, "Next page"));
    assert!(enabled(ui, "First page") && enabled(ui, "Previous page"));

    // What is not a page number is not acted on: the field says where the grid is again.
    for not_a_page in ["0", "three", ""] {
        type_into(ui, "Page", not_a_page);
        submit(ui, "Page");
        settle();
        assert_eq!(value(ui, "Page"), "9", "after typing {not_a_page:?}");
        assert!(find(ui, "No rows on page 9").is_some());
    }
    click(ui, "Previous page");
    pump_until_with(&|| format!("page 8, also empty; {:?}", labels(ui)), || {
        find(ui, "No rows on page 8").is_some()
    });
    click(ui, "First page");
    wait_page(ui, "Rows 1–50");
    assert_eq!(cell(ui, 1, "id").as_deref(), Some("1"));

    // A staged edit belongs to the rows on screen: the page does not change under it.
    edit_cell(ui, 1, "name", "changed");
    assert!(can_save_staged(ui));
    click(ui, "Next page");
    pump_until_with(&|| format!("the refusal; {:?}", labels(ui)), || {
        labels(ui)
            .iter()
            .any(|l| l.contains("Save or discard the staged changes before changing page"))
    });
    type_into(ui, "Page", "2");
    submit(ui, "Page");
    settle();
    assert_eq!(
        value(ui, "Page"),
        "1",
        "the refused page is not left in the field"
    );
    assert!(
        page_counts(ui).starts_with("Rows 1–50 · "),
        "{}",
        page_counts(ui)
    );
    assert_eq!(cell(ui, 1, "id").as_deref(), Some("1"));
    assert!(can_save_staged(ui), "the edit is still staged");
    click(ui, "Discard the changes");
    pump_until("nothing staged", || !can_save_staged(ui));

    // A new order starts at its first page, whatever page the old one was on.
    click(ui, "Next page");
    wait_page(ui, "Rows 51–100");
    click(ui, "name");
    pump_until_with(&|| format!("sorted by name; {:?}", labels(ui)), || {
        cell(ui, 1, "name").as_deref() == Some("n001")
    });
    wait_page(ui, "Rows 1–50");
    assert_eq!(cell(ui, 1, "id").as_deref(), Some("120"));
    assert_eq!(value(ui, "Page"), "1");

    // History holds what was opened and what was sorted, and none of the pages turned: a walk
    // through a table would bury everything else in the list. (The footer quotes the statement
    // of the page on screen, which is a first page here.)
    chord(
        ui,
        &[slint::platform::Key::Control, slint::platform::Key::Shift],
        "H",
    );
    pump_until_with(&|| format!("the history; {:?}", labels(ui)), || {
        listed(ui, "SELECT * FROM main.big ORDER BY id LIMIT 51 OFFSET 0")
    });
    let statements: Vec<String> = labels(ui)
        .into_iter()
        .filter(|l| l.contains("FROM main.big"))
        .collect();
    assert!(
        statements.iter().any(|l| l.contains("ORDER BY name ASC")),
        "the sort is in the history: {statements:?}"
    );
    assert!(
        statements.iter().all(|l| l.ends_with("OFFSET 0")),
        "no page turn is in the history: {statements:?}"
    );
}
