//! V5: SQL Server driven through the UI (navigator, Content, edit, Query, Structure, Manual Commit).
mod ui_common;
use ui_common::*;

#[test]
#[ignore = "needs SQL Server: make db-up-mssql"]
fn mssql_ui_flows() {
    let srv = mssql_fixture();
    srv.reset();
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    sql_server_flow(ui, &srv);
}
