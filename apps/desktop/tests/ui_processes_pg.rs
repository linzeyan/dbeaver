//! V3 item 5 (PostgreSQL): the Processes sheet marks the app's own backend pid.
mod ui_common;
use ui_common::*;

#[test]
#[ignore = "needs PostgreSQL: make db-up (or PG_CONTAINER / PG_PORT)"]
fn processes_sheet_marks_own_pid_postgres() {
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
    check_processes_mark(ui, "SELECT pg_backend_pid()");
    // The marked pid is a live client backend of the server, and not the one this test's own
    // external client uses.
    let rows = open_processes(ui);
    let id = rows
        .iter()
        .find(|r| r.contains("this connection"))
        .unwrap()
        .split('\t')
        .next()
        .unwrap()
        .to_owned();
    let seen = docker_exec(
        &pg_container(),
        &[
            "psql",
            "-U",
            "bench",
            "-d",
            "bench",
            "-At",
            "-c",
            &format!(
                "SELECT count(*) FROM pg_stat_activity WHERE pid = {id} AND backend_type = 'client backend' AND pid <> pg_backend_pid()"
            ),
        ],
    );
    assert_eq!(
        seen, "1",
        "pid {id} is not another client backend in pg_stat_activity"
    );
}
