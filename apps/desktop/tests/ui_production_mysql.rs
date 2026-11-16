//! V5: a Production connection asks before a dangerous statement, and Return does not answer it
//! (MySQL).
mod ui_common;
use ui_common::*;

#[test]
#[ignore = "needs the MySQL container: make db-up-mysql"]
fn production_asks_before_a_dangerous_statement() {
    let srv = mysql_fixture();
    srv.reset();
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    srv.connect(ui, false, true);
    run_in_query_tab(ui, "TRUNCATE TABLE v5_items", "Run");
    let ls = labels(ui);
    assert!(
        ls.iter()
            .any(|l| l == "Run a dangerous statement on a production connection?"),
        "the question: {ls:?}"
    );
    assert!(
        ls.iter()
            .any(|l| l.contains("This connection is marked production")),
        "{ls:?}"
    );
    assert_eq!(srv.items(), V5_ROWS, "nothing ran before the answer");

    // Return is not an answer: the question stays and nothing runs.
    press(ui, slint::platform::Key::Return);
    assert!(
        find(ui, "Run Anyway").is_some(),
        "Return must not answer: {:?}",
        labels(ui)
    );
    assert_eq!(srv.items(), V5_ROWS);

    // Cancel: nothing ran.
    click(ui, "Cancel");
    assert!(find(ui, "Run Anyway").is_none());
    assert_eq!(srv.items(), V5_ROWS, "Cancel ran nothing");

    // Run Anyway: it runs.
    click(ui, "Run");
    click(ui, "Run Anyway");
    pump_until_with(
        &|| format!("the TRUNCATE to run; items {:?}", srv.items()),
        || srv.items().is_empty(),
    );
}
