//! L2b-1: Stop acts on the tab's own statement. Two Query tabs share a connection and so a lane;
//! pressing Stop in the one that is still waiting must not interrupt the statement the other is
//! running (`driver().cancel()` is connection-wide).
mod ui_common;
use ui_common::*;

const SLOW: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 30000000) SELECT count(*) FROM c";

#[test]
fn stop_in_a_queued_query_tab_leaves_the_running_one_alone() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    let first = query_tab(&db.display().to_string());

    // Tab 1 runs a long statement.
    show_query(ui);
    type_into(ui, "SQL editor", SLOW);
    click(ui, "Run");
    pump_until("the long statement to be running", || {
        find(ui, "Stop").is_some()
    });

    // Tab 2 queues behind it; its Stop ends it, not the other.
    chord(ui, &[slint::platform::Key::Control], "t");
    type_into(ui, "SQL editor", "SELECT 2 AS two");
    click(ui, "Run");
    pump_until("the second run to be waiting", || {
        find(ui, "Stop").is_some()
    });
    click(ui, "Stop");
    pump_until("the second tab to be stopped", || find(ui, "Run").is_some());
    assert!(
        find(ui, "two row 1").is_none(),
        "a stopped, queued run runs nothing"
    );

    // Tab 1 was not interrupted: it finishes with the real answer.
    click(ui, &first);
    pump_until_with(
        &|| format!("the long statement's result; {:?}", labels(ui)),
        || find(ui, "count(*) row 1").is_some(),
    );
    assert_eq!(cell(ui, 1, "count(*)").as_deref(), Some("30000000"));
}
