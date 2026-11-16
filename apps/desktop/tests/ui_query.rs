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
    show_query(ui);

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
    // outcome; the statement the script never reached is not. The Query tab's footer quotes the
    // last statement as plain text too, so a row is the control carrying the statement, and
    // "above" is compared by where the rows are drawn, not by their order in the label list.
    let row = |needle: &str| {
        all(ui, needle)
            .into_iter()
            .find(|e| e.accessible_role() != Some(i_slint_backend_testing::AccessibleRole::Text))
            .unwrap_or_else(|| panic!("{needle:?} is not a row of the panel: {ls:?}"))
    };
    let formatted_run = row("select name,qty from items where qty>3 order by id");
    let failed_run = row("SELECT * FROM nope");
    let first_run = row("SELECT name, qty FROM items WHERE qty > 3 ORDER BY id");
    let y = |e: &i_slint_backend_testing::ElementHandle| e.absolute_position().y;
    assert!(
        y(&formatted_run) < y(&failed_run) && y(&failed_run) < y(&first_run),
        "newest first: {ls:?}"
    );
    // The line under a row says how it went: the text drawn inside the row's own box.
    let meta = |r: &i_slint_backend_testing::ElementHandle| {
        let (top, bottom) = (y(r), y(r) + r.size().height);
        outcome_lines(ui)
            .into_iter()
            .find(|(_, t)| *t >= top && *t < bottom)
            .map(|(label, _)| label)
            .unwrap_or_else(|| panic!("no outcome line inside the row: {ls:?}"))
    };
    assert!(meta(&formatted_run).ends_with("2 rows"));
    assert!(meta(&failed_run).ends_with("no such table: nope"));
    assert!(!ls.iter().any(|l| l == "SELECT 2"));
}

/// The panel's outcome lines (`just now · … · 2 rows`), with the y they are drawn at.
fn outcome_lines(ui: &dbclient_desktop::app::AppWindow) -> Vec<(String, f32)> {
    i_slint_backend_testing::ElementQuery::from_root(ui)
        .match_descendants()
        .match_predicate(|e| {
            e.accessible_label()
                .is_some_and(|l| l.starts_with("just now"))
        })
        .find_all()
        .into_iter()
        .map(|e| {
            (
                e.accessible_label().unwrap().to_string(),
                e.absolute_position().y,
            )
        })
        .collect()
}
