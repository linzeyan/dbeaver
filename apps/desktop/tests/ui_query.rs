//! Flow 5: the Query view — run a statement, a script with an error, Format, History.
mod ui_common;
use ui_common::*;

#[test]
fn query_run_script_error_format_history() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    click(ui, "Query");
    pump_until("the SQL editor", || find(ui, "SQL editor").is_some());

    // Type a statement and run it.
    type_into(
        ui,
        "SQL editor",
        "SELECT name, qty FROM items WHERE qty > 3 ORDER BY id",
    );
    click(ui, "Run");
    pump_until("the result grid", || find(ui, "name row 2").is_some());
    assert_eq!(column(ui, "name"), ["apple", "cherry"]);
    assert_eq!(column(ui, "qty"), ["5", "8"]);
    pump_until("the footer", || {
        labels(ui).iter().any(|l| l.starts_with("2 rows"))
    });

    // A script with an error in the second statement.
    type_into(
        ui,
        "SQL editor",
        "SELECT 1;\nSELECT * FROM nope;\nSELECT 2;",
    );
    click(ui, "Run Script");
    pump_until("the script's outcome lines", || {
        labels(ui).iter().any(|l| l.starts_with("Statement 2:"))
    });
    let ls = labels(ui);
    assert!(ls.contains(&"Statement 1: 1 row".to_owned()), "{ls:?}");
    assert!(
        ls.contains(&"Statement 2: no such table: nope".to_owned()),
        "{ls:?}"
    );
    assert!(
        !ls.iter().any(|l| l.starts_with("Statement 3")),
        "the script stops at the error: {ls:?}"
    );
    assert!(
        ls.iter().any(|l| l.starts_with("statement 2 failed")),
        "the failing statement is named in the footer: {ls:?}"
    );

    // Format rewrites the buffer.
    type_into(
        ui,
        "SQL editor",
        "select name,qty from items where qty>3 order by id",
    );
    click(ui, "Format");
    let formatted = value(ui, "SQL editor");
    // One clause per line; the formatter does not change the case of keywords.
    assert_eq!(
        formatted.lines().collect::<Vec<_>>(),
        [
            "select name,qty",
            "from items",
            "where qty>3",
            "order by id"
        ]
    );

    // Run the formatted statement again; History lists the runs.
    click(ui, "Run");
    pump_until("the result again", || find(ui, "name row 2").is_some());
    click(ui, "History and Favorites");
    pump_until("the history panel", || find(ui, "Filter history").is_some());
    let ls = labels(ui);
    // Newest first; the panel flattens each statement to one line. Every run is listed, with its
    // outcome; the statement the script never reached is not.
    let at = |needle: &str| {
        ls.iter()
            .position(|l| l == needle)
            .unwrap_or_else(|| panic!("{needle:?} not in {ls:?}"))
    };
    let formatted_run = at("select name,qty from items where qty>3 order by id");
    let failed_run = at("SELECT * FROM nope");
    let first_run = at("SELECT name, qty FROM items WHERE qty > 3 ORDER BY id");
    assert!(
        formatted_run < failed_run && failed_run < first_run,
        "newest first: {ls:?}"
    );
    assert!(
        ls[formatted_run + 1].ends_with("2 rows"),
        "{:?}",
        ls[formatted_run + 1]
    );
    assert!(
        ls[failed_run + 1].ends_with("no such table: nope"),
        "{:?}",
        ls[failed_run + 1]
    );
    assert!(!ls.iter().any(|l| l == "SELECT 2"));
}
