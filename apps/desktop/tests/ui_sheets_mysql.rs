//! V6 flow 9: Server Processes, Variables and Connection Privileges sheets on MySQL; Cancel Query
//! (the sheet's "End Statement") on a statement another client is running.
mod ui_common;
use dbclient_desktop::app::{PrivilegesUi, ProcessesUi, VariablesUi};
use slint::{ComponentHandle, Model};
use ui_common::*;

fn mysql(sql: &str) -> String {
    docker_exec(
        "mysql-test",
        &["mysql", "-uroot", "-ptest", "-N", "-B", "test", "-e", sql],
    )
}

#[test]
#[ignore = "needs the MySQL container: make db-up-mysql"]
fn processes_variables_and_privileges_sheets() {
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_server(ui, "MySQL", 53306, "test", "root", "test", "test");

    // Variables: rows, then the filter narrows them.
    let v = ui.global::<VariablesUi>();
    assert!(v.get_can_open());
    v.invoke_show();
    pump_until_with(&|| format!("variables; {:?}", labels(ui)), || {
        v.get_open() && !v.get_busy() && v.get_rows().row_count() > 50
    });
    assert!(v.get_rows().iter().any(|r| r.name == "max_connections"));
    type_into(ui, "Filter variables", "max_connections");
    pump_until_with(&|| format!("filtered; {:?}", labels(ui)), || {
        let n = v.get_rows().row_count();
        (1..10).contains(&n)
    });
    assert!(
        v.get_rows()
            .iter()
            .all(|r| { r.name.contains("max_connections") || r.value.contains("max_connections") })
    );
    click(ui, "Close");
    pump_until("variables closed", || !v.get_open());

    // Connection Privileges: the grants of root.
    let p = ui.global::<PrivilegesUi>();
    assert!(p.get_can_open());
    p.invoke_show();
    pump_until_with(&|| format!("privileges; {:?}", labels(ui)), || {
        p.get_open() && !p.get_busy() && (p.get_rows().row_count() > 0 || !p.get_empty().is_empty())
    });
    // The driver's `login_info` answers with the account and its `SHOW GRANTS`; the sheet draws them.
    assert!(p.get_failure().is_empty(), "{:?}", p.get_failure());
    assert!(
        p.get_empty().is_empty(),
        "MySQL has accounts to report: {:?}",
        p.get_empty()
    );
    let rows: Vec<(String, String)> = p
        .get_rows()
        .iter()
        .map(|r| (r.label.to_string(), r.value.to_string()))
        .collect();
    eprintln!("privileges rows: {rows:?}");
    assert_eq!(rows[0].0, "Connected as", "{rows:?}");
    assert!(rows[0].1.starts_with("root@"), "{rows:?}");
    assert!(
        rows.iter().any(|(l, v)| l == "Database" && v == "test"),
        "{rows:?}"
    );
    let grant = rows
        .iter()
        .find(|(l, v)| l == "Grant" && v.starts_with("GRANT "))
        .unwrap_or_else(|| panic!("root's grants are listed: {rows:?}"));
    assert!(
        find(ui, &grant.1).is_some(),
        "a grant is on screen: {:?}",
        grant.1
    );
    click(ui, "Close");
    pump_until("privileges closed", || !p.get_open());

    // Processes: rows, own connection marked once; Cancel Query ends a second client's statement.
    let mut sleeper = std::process::Command::new("docker")
        .args([
            "exec",
            "mysql-test",
            "mysql",
            "-uroot",
            "-ptest",
            "test",
            "-e",
            "SELECT SLEEP(120) AS v6_sleeper",
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("docker");
    let listed = || {
        mysql(
            "SELECT COUNT(*) FROM information_schema.PROCESSLIST WHERE INFO LIKE 'SELECT SLEEP(120)%'",
        )
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while listed() != "1" {
        assert!(
            std::time::Instant::now() < deadline,
            "the second client never started"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let rows = open_processes(ui);
    assert_eq!(
        rows.iter()
            .filter(|r| r.contains("this connection"))
            .count(),
        1,
        "{rows:?}"
    );
    let sleeping = rows
        .iter()
        .find(|r| r.contains("SLEEP(120)"))
        .unwrap_or_else(|| panic!("the second client's statement is listed: {rows:?}"))
        .replace('\t', " ");
    let g = ui.global::<ProcessesUi>();
    click(ui, &sleeping);
    pump_until("a row selected", || g.get_selected() >= 0);
    assert!(g.get_can_cancel());
    click(ui, "Cancel Query");
    pump_until_with(&|| format!("the question; {:?}", labels(ui)), || {
        g.get_confirm() == 1
    });
    // The question's own button is the last "Cancel Query" in the tree.
    all(ui, "Cancel Query")
        .last()
        .unwrap()
        .invoke_accessible_default_action();
    settle();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while listed() != "0" {
        assert!(
            std::time::Instant::now() < deadline,
            "the statement kept running after Cancel Query; failure {:?}, notice {:?}",
            g.get_failure(),
            g.get_notice()
        );
        settle();
    }
    // The second client's `mysql` exits (interrupted) once its statement is ended.
    let status = loop {
        if let Some(s) = sleeper.try_wait().unwrap() {
            break s;
        }
        assert!(std::time::Instant::now() < deadline + std::time::Duration::from_secs(10));
        settle();
    };
    eprintln!("second client exited: {status}");
}
