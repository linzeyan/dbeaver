//! L1 change 5: a script gets Result tabs and a Summary (status chip, statement, counts, time;
//! the server's message on a failure), and Collapse hands the height back to the editor.
mod ui_common;
use ui_common::*;

#[test]
fn script_summary_result_tabs_and_collapse() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    run_in_query_tab(
        ui,
        "SELECT name FROM items ORDER BY id;\nSELECT * FROM nope;",
        "Run Script",
    );
    pump_until_with(&|| format!("the summary; {:?}", labels(ui)), || {
        labels(ui).iter().any(|l| l.starts_with("Statement 2:"))
    });
    // A script opens on its Summary; statement 1 has a Result tab, statement 2 (failed) has none.
    assert!(find(ui, "Summary").is_some());
    assert!(find(ui, "Result 1").is_some());
    assert!(find(ui, "Result 2").is_none());
    assert!(
        labels(ui).iter().any(|l| l == "error"),
        "the status chip: {:?}",
        labels(ui)
    );
    assert!(labels(ui).iter().any(|l| l == "ok"));
    assert!(row_count(ui) == 0, "the grid is not the Summary");

    // The Result tab shows the rows; the Summary tab brings the table back.
    click(ui, "Result 1");
    pump_until("the rows", || {
        cell(ui, 1, "name").as_deref() == Some("apple")
    });
    click(ui, "Summary");
    assert!(labels(ui).iter().any(|l| l.starts_with("Statement 2:")));

    // Collapse: the results area goes, the editor grows.
    let before = get(ui, "SQL editor").size().height;
    click(ui, "Collapse results");
    assert!(labels(ui).iter().all(|l| !l.starts_with("Statement 2:")));
    let after = get(ui, "SQL editor").size().height;
    assert!(after > before + 100.0, "editor {before} -> {after}");
    click(ui, "Expand results");
    assert!(labels(ui).iter().any(|l| l.starts_with("Statement 2:")));
}
