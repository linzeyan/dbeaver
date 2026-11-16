//! V5: MySQL driven through the UI (navigator, Content, edit, Query, Structure, Manual Commit).
mod ui_common;
use ui_common::*;

#[test]
#[ignore = "needs the MySQL container: make db-up-mysql"]
fn mysql_ui_flows() {
    let srv = mysql_fixture();
    srv.reset();
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    sql_server_flow(ui, &srv);
}
