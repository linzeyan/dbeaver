//! F5: how many rows a page holds. The footer's menu changes it for the tab, and its last line
//! makes that size the one tables open with (`content_page_size` in settings.json).
mod ui_common;
use ui_common::*;

/// Three tables of 250 rows: one to change the size on, one opened before the default changes
/// and one after.
fn fixture(h: &Harness) -> std::path::PathBuf {
    let path = h.dir.path().join("sizes.db");
    let c = rusqlite::Connection::open(&path).unwrap();
    for table in ["first", "second", "third"] {
        c.execute_batch(&format!(
            "CREATE TABLE {table}(id INTEGER PRIMARY KEY, name TEXT);
             WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 250)
             INSERT INTO {table} SELECT x, 'row ' || x FROM n;"
        ))
        .unwrap();
    }
    path
}

fn stored_settings(h: &Harness) -> serde_json::Value {
    let path = h.config_dir().join("dbclient").join("settings.json");
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
        Err(_) => serde_json::Value::Null,
    }
}

#[test]
fn a_page_size_is_the_tabs_until_it_is_made_the_default() {
    let h = Harness::init();
    let db = fixture(&h);
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    open_content(ui, "first", "id row 1");
    wait_page(ui, "Rows 1–50");
    assert_eq!(value(ui, "Rows per page"), "50 rows");

    // The menu offers the four sizes; 100 rows is then what this tab reads.
    click(ui, "Rows per page");
    for size in ["50 rows", "100 rows", "500 rows", "1000 rows"] {
        assert!(listed(ui, size), "{size}: {:?}", labels(ui));
    }
    click(ui, "100 rows");
    wait_page(ui, "Rows 1–100");
    assert_eq!(value(ui, "Rows per page"), "100 rows");
    assert!(!listed(ui, "500 rows"), "choosing closes the menu");
    assert_ne!(
        stored_settings(&h)["content_page_size"],
        100,
        "a size picked for a tab is not the default"
    );

    // The row that was first on screen stays on screen when the size changes: rows 101–200 are
    // page 2 of 100 and start page 3 of 50.
    click(ui, "Next page");
    wait_page(ui, "Rows 101–200");
    click(ui, "Rows per page");
    click(ui, "50 rows");
    wait_page(ui, "Rows 101–150");
    assert_eq!(value(ui, "Page"), "3");
    click(ui, "Rows per page");
    click(ui, "100 rows");
    wait_page(ui, "Rows 101–200");
    assert_eq!(value(ui, "Page"), "2");

    // Another table, in its own tab, still opens with the default.
    open_content(ui, "second", "id row 1");
    wait_page(ui, "Rows 1–50");
    // And the first tab kept its own size and its page: its first row is the table's 101st.
    open_content(ui, "first", "id row 101");
    wait_page(ui, "Rows 101–200");

    // A staged edit refuses a new size as it refuses a new page.
    edit_cell(ui, 101, "name", "changed");
    click(ui, "Rows per page");
    click(ui, "500 rows");
    pump_until_with(&|| format!("the refusal; {:?}", labels(ui)), || {
        labels(ui)
            .iter()
            .any(|l| l.contains("Save or discard the staged changes before changing page"))
    });
    assert_eq!(value(ui, "Rows per page"), "100 rows");
    assert!(
        page_counts(ui).starts_with("Rows 101–200 · "),
        "{}",
        page_counts(ui)
    );
    click(ui, "Discard the changes");
    pump_until("nothing staged", || !can_save_staged(ui));

    // The menu's last line makes this tab's size the default: it is written at once, and the
    // line then says so instead of offering it again.
    click(ui, "Rows per page");
    click(ui, "Make 100 rows the default");
    assert_eq!(stored_settings(&h)["content_page_size"], 100);
    click(ui, "Rows per page");
    assert!(!enabled(ui, "100 rows is the default"));
    click(ui, "100 rows");

    // A table opened from now on has 100 rows a page.
    open_content(ui, "third", "id row 1");
    wait_page(ui, "Rows 1–100");
    assert_eq!(value(ui, "Rows per page"), "100 rows");
}
