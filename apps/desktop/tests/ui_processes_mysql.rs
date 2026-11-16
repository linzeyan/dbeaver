//! V3 item 5 (MySQL): the Processes sheet marks the app's own thread id.
mod ui_common;
use ui_common::*;

#[test]
#[ignore = "needs the MySQL container: make db-up-mysql"]
fn processes_sheet_marks_own_thread_id_mysql() {
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_server(ui, "MySQL", 53306, "test", "root", "test", "test");
    check_processes_mark(ui, "SELECT CONNECTION_ID()");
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
        "mysql-test",
        &[
            "mysql",
            "-uroot",
            "-ptest",
            "-N",
            "-e",
            &format!(
                "SELECT COUNT(*) FROM information_schema.PROCESSLIST WHERE ID = {id} AND ID <> CONNECTION_ID()"
            ),
        ],
    );
    assert!(
        seen.ends_with('1'),
        "thread {id} is not another connection in PROCESSLIST: {seen}"
    );
}
