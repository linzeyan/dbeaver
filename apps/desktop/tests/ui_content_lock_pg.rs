//! A table open in the Content tab holds no lock on the server once its rows are on screen.
//! Its own file: the Slint window is one per process.
mod ui_common;
use ui_common::*;

/// How many locks backends other than this `psql` hold on `public.<table>`.
fn locks_on(table: &str) -> String {
    psql(&format!(
        "SELECT count(*) FROM pg_locks WHERE relation = 'public.{table}'::regclass AND pid <> pg_backend_pid()"
    ))
}

/// Pumps the app until nothing holds a lock on the table. `false` after [`TIMEOUT`], so that the
/// test can report both views instead of stopping at the first.
fn released(table: &str) -> bool {
    let deadline = std::time::Instant::now() + TIMEOUT;
    while std::time::Instant::now() < deadline {
        if locks_on(table) == "0" {
            return true;
        }
        settle();
    }
    false
}

/// The reason the Content tab reads a page and closes: a cursor left open keeps its transaction,
/// and on PostgreSQL that is ACCESS SHARE on the table for as long as the tab shows it — every
/// other connection's ALTER or DROP of that table waits behind it. 20000 rows are far more than a
/// page, and nothing here scrolls: the lock must go without the user reading to the end.
#[test]
#[ignore = "needs PostgreSQL: make db-up (or PG_CONTAINER / PG_PORT)"]
fn a_table_shown_in_content_holds_no_lock() {
    psql("DROP TABLE IF EXISTS public.f5_big");
    psql("CREATE TABLE public.f5_big(id int PRIMARY KEY, a int)");
    psql("INSERT INTO public.f5_big SELECT g, g FROM generate_series(1, 20000) g");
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
    pump_until("f5_big", || find(ui, "f5_big").is_some());
    click(ui, "f5_big");
    click(ui, "Content");
    pump_until("the first rows", || find(ui, "id row 1").is_some());
    let with_content = released("f5_big");

    // The next page is another statement, and it leaves nothing open either.
    click(ui, "Next page");
    wait_page(ui, "Rows 51–100");
    assert_eq!(cell(ui, 51, "id").as_deref(), Some("51"));
    let with_content = with_content && released("f5_big");

    click(ui, "Structure");
    pump_until("the columns", || find(ui, "a").is_some());
    let with_structure = released("f5_big");

    assert!(
        with_content && with_structure,
        "locks left on public.f5_big: Content in front released={with_content}, \
         Structure in front released={with_structure}"
    );
    // Another connection can change the table while the tab still shows it.
    psql("DROP TABLE public.f5_big");
}
