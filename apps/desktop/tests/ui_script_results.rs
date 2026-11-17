//! F3 item 8: a script keeps every result set it produced, each on its own Result tab (one page of
//! rows each), and a Summary row opens its statement's result.
mod ui_common;
use ui_common::*;

#[test]
fn every_select_of_a_script_keeps_its_own_result() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    run_in_query_tab(
        ui,
        "SELECT name FROM items ORDER BY id;\n\
         SELECT qty FROM items ORDER BY id;\n\
         WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 1500) SELECT x FROM c;",
        "Run Script",
    );
    pump_until_with(&|| format!("the summary; {:?}", labels(ui)), || {
        labels(ui).iter().any(|l| l.starts_with("Statement 3:"))
    });
    for tab in ["Result 1", "Result 2", "Result 3"] {
        assert!(find(ui, tab).is_some(), "{tab}: {:?}", labels(ui));
    }

    // An earlier result is not replaced by the later ones: it shows its own rows.
    click(ui, "Result 1");
    pump_until("Result 1's rows", || {
        cell(ui, 1, "name").as_deref() == Some("apple")
    });
    click(ui, "Result 2");
    pump_until("Result 2's rows", || {
        cell(ui, 1, "qty").as_deref() == Some("5") && cell(ui, 1, "name").is_none()
    });
    assert!(
        labels(ui).iter().all(|l| !l.contains("not kept")),
        "{:?}",
        labels(ui)
    );

    // Past one page the result says it is a page: the statement returned 1,500 rows.
    click(ui, "Result 3");
    pump_until("Result 3's rows", || {
        cell(ui, 1, "x").as_deref() == Some("1")
    });
    assert!(
        labels(ui)
            .iter()
            .any(|l| l.starts_with("first 1,000 of 1,500 rows")),
        "{:?}",
        labels(ui)
    );

    // A Summary row opens that statement's result.
    click(ui, "Summary");
    click_last(ui, "Statement 1: 5 rows");
    pump_until("Statement 1's rows", || {
        cell(ui, 1, "name").as_deref() == Some("apple")
    });
}
