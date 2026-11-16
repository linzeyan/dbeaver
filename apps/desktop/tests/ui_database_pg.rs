//! V6 flow 4 (PostgreSQL part): Empty a table, database New / Drop, and the refusal the app gives
//! for the database the tab is connected to. The context menu is not drivable: the callbacks its
//! items call are invoked with the navigator row's index.
mod ui_common;
use dbclient_desktop::app::{AppWindow, DdlUi, NavState};
use slint::{ComponentHandle, Model};
use ui_common::*;

fn row_of(ui: &AppWindow, label: &str) -> i32 {
    ui.global::<NavState>()
        .get_rows()
        .iter()
        .position(|r| r.label == label)
        .unwrap_or_else(|| panic!("no navigator row {label:?}; {:?}", labels(ui))) as i32
}

#[test]
#[ignore = "needs PostgreSQL: make db-up (or PG_CONTAINER / PG_PORT)"]
fn empty_a_table_and_create_and_drop_a_database() {
    psql("DROP DATABASE IF EXISTS v6_db");
    psql("DROP TABLE IF EXISTS public.v6_e");
    psql("CREATE TABLE public.v6_e AS SELECT g AS id FROM generate_series(1, 4) g");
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
    click(ui, "public");
    pump_until("v6_e", || find(ui, "v6_e").is_some());
    let nav = ui.global::<NavState>();

    // Empty.
    nav.invoke_empty_relation(row_of(ui, "v6_e"));
    let sql = sheet_sql(ui);
    assert!(sql.contains("TRUNCATE") && sql.contains("v6_e"), "{sql}");
    click(ui, "Empty");
    pump_until_with(&|| format!("emptied; {:?}", labels(ui)), || {
        psql("SELECT count(*) FROM public.v6_e") == "0"
    });
    assert_eq!(
        psql("SELECT count(*) FROM pg_tables WHERE tablename='v6_e'"),
        "1"
    );

    // The database this tab is connected to cannot be dropped: the app says why, no sheet opens.
    nav.invoke_drop_database(row_of(ui, "bench"));
    pump_until_with(&|| format!("the refusal; {:?}", labels(ui)), || {
        labels(ui)
            .iter()
            .any(|l| l.starts_with("This tab is connected to the database bench"))
    });
    assert!(find(ui, "SQL that will run").is_none());
    assert_eq!(
        psql("SELECT count(*) FROM pg_database WHERE datname='bench'"),
        "1"
    );

    // New database.
    ui.global::<DdlUi>().invoke_new_database();
    pump_until("the name field", || find(ui, "Name").is_some());
    type_into(ui, "Name", "v6_db");
    let sql = sheet_sql(ui);
    assert!(
        sql.contains("CREATE DATABASE") && sql.contains("v6_db"),
        "{sql}"
    );
    click(ui, "Create");
    pump_until_with(&|| format!("created; {:?}", labels(ui)), || {
        psql("SELECT count(*) FROM pg_database WHERE datname='v6_db'") == "1"
    });
    // Listed in the navigator itself (not just on screen somewhere: the open sheet also says v6_db).
    pump_until_with(&|| format!("listed; {:?}", labels(ui)), || {
        ui.global::<NavState>()
            .get_rows()
            .iter()
            .any(|r| r.label == "v6_db")
    });

    // Drop it.
    nav.invoke_drop_database(row_of(ui, "v6_db"));
    let sql = sheet_sql(ui);
    assert!(
        sql.contains("DROP DATABASE") && sql.contains("v6_db"),
        "{sql}"
    );
    click(ui, "Drop");
    pump_until_with(&|| format!("dropped; {:?}", labels(ui)), || {
        psql("SELECT count(*) FROM pg_database WHERE datname='v6_db'") == "0"
    });
    psql("DROP TABLE public.v6_e");
}
