//! V6 flow 6 (PostgreSQL to SQLite): transfer a PostgreSQL table into a SQLite file's table.
mod ui_common;
use dbclient_desktop::app::TransferUi;
use slint::ComponentHandle;
use ui_common::*;

#[test]
#[ignore = "needs PostgreSQL: make db-up (or PG_CONTAINER / PG_PORT)"]
fn transfer_postgres_to_sqlite() {
    psql("DROP TABLE IF EXISTS public.v6_src");
    psql(
        "CREATE TABLE public.v6_src AS SELECT g AS id, 'n' || g AS name FROM generate_series(1, 7) g",
    );
    let h = Harness::init();
    let target = h.dir.path().join("target.db");
    rusqlite::Connection::open(&target)
        .unwrap()
        .execute_batch("CREATE TABLE v6_dst(id INTEGER, name TEXT);")
        .unwrap();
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
    pump_until("v6_src", || find(ui, "v6_src").is_some());
    click(ui, "v6_src");
    click(ui, "Content");
    pump_until("the grid", || find(ui, "name row 1").is_some());
    wait_rows(ui, 7);
    click(ui, "New connection tab");
    quick_connect_sqlite(ui, &target);
    // The source is the PostgreSQL table's own tab.
    click(ui, "v6_src");
    pump_until("the source grid", || find(ui, "name row 1").is_some());

    let g = ui.global::<TransferUi>();
    assert!(g.get_can_transfer());
    g.invoke_transfer();
    pump_until("the transfer sheet", || find(ui, "Target table").is_some());
    assert_eq!(value(ui, "Target connection"), target.to_str().unwrap());
    type_into(ui, "Target table", "v6_dst");
    click(ui, "Transfer");
    pump_until_with(&|| format!("the notice; {:?}", labels(ui)), || {
        labels(ui)
            .iter()
            .any(|l| l.starts_with("Transferred 7 rows into v6_dst"))
    });
    let c = rusqlite::Connection::open(&target).unwrap();
    let got: Vec<(i64, String)> = c
        .prepare("SELECT id, name FROM v6_dst ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .map(|r| r.unwrap())
        .collect();
    assert_eq!(got.len(), 7);
    assert_eq!(got[6], (7, "n7".to_owned()));
    psql("DROP TABLE public.v6_src");
}
