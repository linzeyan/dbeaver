//! V3 item 4: Stop during a running script statement on PostgreSQL.
mod ui_common;
use std::time::{Duration, Instant};
use ui_common::*;

#[test]
#[ignore = "needs PostgreSQL: make db-up (or PG_CONTAINER / PG_PORT)"]
fn stop_ends_a_sleeping_script_statement() {
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_server(
        ui,
        "PostgreSQL",
        pg_port(),
        "bench",
        "bench",
        "bench",
        "public",
    );
    click(ui, "Query");
    pump_until("the SQL editor", || find(ui, "SQL editor").is_some());
    type_into(
        ui,
        "SQL editor",
        "SELECT 1;\nSELECT pg_sleep(30);\nSELECT 3;",
    );
    click(ui, "Run Script");
    // Statement 1 finishes, statement 2 is sleeping: the status bar offers Stop.
    pump_until_with(
        &|| {
            format!(
                "statement 1's outcome while 2 sleeps; labels {:?}",
                labels(ui)
            )
        },
        || labels(ui).iter().any(|l| l == "Statement 1: 1 row"),
    );
    settle();
    assert!(
        labels(ui).iter().any(|l| l == "Statement 2: running…"),
        "statement 2 must still be running: {:?}",
        labels(ui)
    );
    let pressed = Instant::now();
    // The toolbar's Run button turns into Stop while running; so does the status bar's.
    click(ui, "Stop");
    pump_until_with(
        &|| format!("Stop to end the script; labels {:?}", labels(ui)),
        || {
            labels(ui)
                .iter()
                .any(|l| l.starts_with("Statement 2:") && l != "Statement 2: running…")
        },
    );
    let took = pressed.elapsed();
    assert!(
        took < Duration::from_secs(3),
        "Stop took {took:?} (the statement sleeps for 30 s)"
    );
    settle();
    let ls = labels(ui);
    assert!(
        !ls.iter().any(|l| l.starts_with("Statement 3")),
        "statement 3 must not run after Stop: {ls:?}"
    );
    let s2 = ls
        .iter()
        .find(|l| l.starts_with("Statement 2:"))
        .unwrap()
        .to_lowercase();
    assert!(
        s2.contains("cancel") || s2.contains("stopped"),
        "the outcome row for statement 2 should say it was cancelled/stopped: {s2:?}"
    );
    eprintln!(
        "Stop took {took:?}; outcome rows: {:?}",
        ls.iter()
            .filter(|l| l.starts_with("Statement") || l.contains("statement"))
            .collect::<Vec<_>>()
    );
    // No query left running server-side (the cancel is a request to the server: give it a moment).
    let mut left = String::new();
    for _ in 0..20 {
        left = docker_exec(
            &pg_container(),
            &[
                "psql",
                "-U",
                "bench",
                "-d",
                "bench",
                "-At",
                "-c",
                "SELECT count(*) FROM pg_stat_activity WHERE query LIKE 'SELECT pg_sleep(30)%' AND state = 'active'",
            ],
        );
        if left == "0" {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    assert_eq!(
        left, "0",
        "pg_sleep(30) is still running on the server 5 s after Stop"
    );
    // The tab is usable afterwards.
    assert!(
        find(ui, "Run").is_some(),
        "Run button is back: {:?}",
        labels(ui)
    );
}
