//! L2c: the Query tab's database picker on MySQL, where a database is a schema: the menu lists the
//! server's schemas and choosing one runs the buffer on a session opened on it.
mod ui_common;
use ui_common::*;

#[test]
#[ignore = "needs the MySQL container: make db-up-mysql"]
fn the_database_picker_lists_mysql_schemas_and_moves_the_tab() {
    let srv = mysql_fixture();
    (srv.external)("DROP DATABASE IF EXISTS l2c_second");
    (srv.external)("CREATE DATABASE l2c_second");
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_server(
        ui,
        srv.kind,
        srv.port,
        srv.database,
        srv.user,
        srv.password,
        "test",
    );

    assert_eq!(value(ui, "Query database"), "test");
    click(ui, "Query database");
    pump_until_with(&|| format!("the schema list; {:?}", labels(ui)), || {
        find(ui, "Use database l2c_second").is_some()
    });
    assert!(find(ui, "Use database test").is_some());
    click(ui, "Use database l2c_second");
    pump_until_with(&|| format!("the tab to move; {:?}", labels(ui)), || {
        value(ui, "Query database") == "l2c_second"
    });
    type_into(ui, "SQL editor", "SELECT DATABASE() AS db");
    click(ui, "Run");
    pump_until_with(
        &|| format!("the new schema's answer; {:?}", labels(ui)),
        || cell(ui, 1, "db").as_deref() == Some("l2c_second"),
    );
    drop(started);
    (srv.external)("DROP DATABASE IF EXISTS l2c_second");
}
