//! A Structure-tab sheet changing a column of the relation the Content tab is still reading.
//! Its own file: UI tests of one binary run on parallel threads, and the Slint window is one per process.
mod ui_common;
use ui_common::*;

/// A browse whose cursor is not at its end holds ACCESS SHARE on the table, and ALTER COLUMN needs
/// ACCESS EXCLUSIVE: the Structure sheet's Alter used to wait for ever behind the grid's own cursor.
/// 20000 rows are more than one batch (`BATCH_ROWS`), so the cursor is still open when Alter runs.
#[test]
#[ignore = "needs PostgreSQL: make db-up (or PG_CONTAINER / PG_PORT)"]
fn alter_column_while_content_cursor_is_open() {
    psql("DROP TABLE IF EXISTS public.v6_big");
    psql("CREATE TABLE public.v6_big(id int PRIMARY KEY, a int)");
    psql("INSERT INTO public.v6_big SELECT g, g FROM generate_series(1, 20000) g");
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
    pump_until("v6_big", || find(ui, "v6_big").is_some());
    click(ui, "v6_big");
    click(ui, "Content");
    pump_until("the first batch", || status(ui).contains(" rows ·"));
    click(ui, "Structure");
    pump_until("the columns", || find(ui, "a").is_some());

    select_structure_row(ui, "columns", "a");
    open_structure_sheet(ui, "edit-column");
    choose(ui, "Type", "Text");
    sheet_sql(ui);
    click(ui, "Alter");
    wait_sheet_closed(ui);
    assert_eq!(
        psql(
            "SELECT data_type FROM information_schema.columns WHERE table_name='v6_big' AND column_name='a'"
        ),
        "text"
    );
    // No DROP: the re-read in the Content tab leaves a cursor holding ACCESS SHARE on the table while
    // the Structure tab is showing (measured: pg_locks on public.v6_big stayed non-zero while the app
    // was pumped), and `psql` blocks the thread that pumps the app, so a DROP here waits for ever.
    // Each run starts with DROP ... IF EXISTS on a throwaway server.
}
