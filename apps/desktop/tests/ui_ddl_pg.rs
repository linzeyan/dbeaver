//! V6 flows 2 (Edit type) and 3: Column type change, Index New / Drop and Constraint add / drop on
//! PostgreSQL, each through its sheet from the Structure tab.
mod ui_common;
use ui_common::*;

#[test]
#[ignore = "needs PostgreSQL: make db-up (or PG_CONTAINER / PG_PORT)"]
fn column_type_index_and_constraint_sheets() {
    psql("DROP TABLE IF EXISTS public.v6_t");
    psql("CREATE TABLE public.v6_t(id int PRIMARY KEY, a int, b text)");
    psql("INSERT INTO public.v6_t VALUES (1, 10, 'x'), (2, 20, 'y')");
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
    pump_until("v6_t", || find(ui, "v6_t").is_some());
    click(ui, "v6_t");
    click(ui, "Structure");
    pump_until("the columns", || find(ui, "b").is_some());

    // Edit type: a int -> text; the data survives the cast.
    select_structure_row(ui, "columns", "a");
    open_structure_sheet(ui, "edit-column");
    choose(ui, "Type", "Text");
    let sql = sheet_sql(ui);
    assert!(
        sql.contains("ALTER COLUMN") && sql.contains("TYPE"),
        "{sql}"
    );
    click(ui, "Alter");
    wait_sheet_closed(ui);
    pump_until_with(&|| format!("the type changed; {:?}", labels(ui)), || {
        psql(
            "SELECT data_type FROM information_schema.columns WHERE table_name='v6_t' AND column_name='a'",
        ) == "text"
    });
    assert_eq!(psql("SELECT a FROM public.v6_t ORDER BY id"), "10\n20");

    // New index on b.
    open_structure_sheet(ui, "new-index");
    type_into(ui, "Index name", "v6_t_b");
    choose(ui, "Key column", "b");
    let sql = sheet_sql(ui);
    assert!(
        sql.contains("CREATE INDEX") && sql.contains("v6_t_b"),
        "{sql}"
    );
    click(ui, "Create");
    wait_sheet_closed(ui);
    pump_until_with(&|| format!("the index exists; {:?}", labels(ui)), || {
        psql("SELECT count(*) FROM pg_indexes WHERE indexname='v6_t_b'") == "1"
    });
    pump_until_with(&|| format!("the index listed; {:?}", labels(ui)), || {
        find(ui, "v6_t_b").is_some()
    });
    // Drop it.
    select_structure_row(ui, "indexes", "v6_t_b");
    open_structure_sheet(ui, "drop-index");
    let sql = sheet_sql(ui);
    assert!(
        sql.contains("DROP INDEX") && sql.contains("v6_t_b"),
        "{sql}"
    );
    click(ui, "Drop");
    wait_sheet_closed(ui);
    pump_until_with(&|| format!("the index dropped; {:?}", labels(ui)), || {
        psql("SELECT count(*) FROM pg_indexes WHERE indexname='v6_t_b'") == "0"
    });

    // Constraint: CHECK (id > 0), then drop it.
    open_structure_sheet(ui, "new-check");
    type_into(ui, "Constraint name", "v6_t_pos");
    type_into(ui, "Check condition", "id > 0");
    let sql = sheet_sql(ui);
    assert!(sql.contains("CHECK") && sql.contains("v6_t_pos"), "{sql}");
    click(ui, "Add");
    wait_sheet_closed(ui);
    pump_until_with(
        &|| format!("the constraint exists; {:?}", labels(ui)),
        || psql("SELECT count(*) FROM pg_constraint WHERE conname='v6_t_pos'") == "1",
    );
    pump_until_with(
        &|| format!("the constraint listed; {:?}", labels(ui)),
        || find(ui, "v6_t_pos").is_some(),
    );
    select_structure_row(ui, "constraints", "v6_t_pos");
    open_structure_sheet(ui, "drop-constraint");
    let sql = sheet_sql(ui);
    assert!(
        sql.contains("DROP CONSTRAINT") && sql.contains("v6_t_pos"),
        "{sql}"
    );
    click(ui, "Drop");
    wait_sheet_closed(ui);
    pump_until_with(
        &|| format!("the constraint dropped; {:?}", labels(ui)),
        || psql("SELECT count(*) FROM pg_constraint WHERE conname='v6_t_pos'") == "0",
    );
    // No DROP: the re-read in the Content tab leaves a cursor holding ACCESS SHARE on the table while
    // the Structure tab is showing (measured: pg_locks on public.v6_t stayed non-zero while the app
    // was pumped), and `psql` blocks the thread that pumps the app, so a DROP here waits for ever.
    // Each run starts with DROP ... IF EXISTS on a throwaway server.
}
