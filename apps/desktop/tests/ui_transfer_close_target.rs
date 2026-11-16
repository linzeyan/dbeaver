//! V7 open bug (V6): closing the TARGET tab in the middle of a transfer stops the task too: the
//! source keeps nothing running against a connection nobody can see.
mod ui_common;
use dbclient_desktop::app::TransferUi;
use slint::ComponentHandle;
use std::time::{Duration, Instant};
use ui_common::*;

const ROWS: i64 = 3_000_000;

fn target_rows(path: &std::path::Path) -> i64 {
    let c = rusqlite::Connection::open(path).unwrap();
    c.query_row("SELECT count(*) FROM big", [], |r| r.get(0))
        .unwrap_or(0)
}

#[test]
fn closing_the_target_tab_stops_the_transfer() {
    let h = Harness::init();
    let left = h.fixture_db();
    let right = h.dir.path().join("right.db");
    rusqlite::Connection::open(&left)
        .unwrap()
        .execute_batch(&format!(
            "CREATE TABLE big(n INTEGER);
             WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c WHERE n < {ROWS})
             INSERT INTO big SELECT n FROM c;"
        ))
        .unwrap();
    rusqlite::Connection::open(&right)
        .unwrap()
        .execute_batch("CREATE TABLE big(n INTEGER);")
        .unwrap();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &left);
    open_content(ui, "big", "n row 1");
    click(ui, "New connection tab");
    quick_connect_sqlite(ui, &right);
    // The source is the Object tab of the table opened on the first connection.
    click(ui, "big");
    pump_until("the source tab's grid", || find(ui, "n row 1").is_some());
    ui.global::<TransferUi>().invoke_transfer();
    pump_until("the transfer sheet", || find(ui, "Target table").is_some());
    type_into(ui, "Target table", "big");
    click(ui, "Transfer");
    pump_until("rows arriving in the target", || target_rows(&right) > 0);

    // Closing a tab no longer closes its connection (D7); Disconnect on the target's row closes the
    // connection the rows were going to, and its tabs with it.
    let target = right.display().to_string();
    let target_tab = format!("Close {}", query_tab(&target));
    conn_action(ui, &target, "disconnect");
    pump_until("the target's tab to close", || {
        find(ui, &target_tab).is_none()
    });
    // Let any in-flight batch land, then the count must stay put.
    let until = Instant::now() + Duration::from_millis(1500);
    pump_until("a moment to pass", || Instant::now() > until);
    let first = target_rows(&right);
    let until = Instant::now() + Duration::from_millis(2000);
    pump_until("a moment to pass", || Instant::now() > until);
    let second = target_rows(&right);
    assert!(first < ROWS, "the transfer finished before the tab closed");
    assert_eq!(
        first, second,
        "the transfer kept running after its connection closed"
    );
}
