//! V3 item 6 (big table, cursor not at its end): drop a table from the navigator while its Content tab is open (PostgreSQL).
//! parity.md: a finished-but-undropped Cursor holds its transaction and an ACCESS SHARE lock, so
//! the DROP would wait forever.
mod ui_common;
use ui_common::*;

fn psql(sql: &str) -> String {
    docker_exec(
        "pg-bench",
        &["psql", "-U", "bench", "-d", "bench", "-At", "-c", sql],
    )
}

#[test]
#[ignore = "needs the bench PostgreSQL: make db-up"]
fn drop_a_table_with_a_partly_read_cursor() {
    psql("DROP TABLE IF EXISTS public.v3_drop_big");
    psql(
        "CREATE TABLE public.v3_drop_big AS SELECT g AS id, 'row ' || g AS label FROM generate_series(1, 200000) g",
    );
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_server(ui, "PostgreSQL", 55432, "bench", "bench", "bench", "public");
    click(ui, "public");
    pump_until("the table in the navigator", || {
        find(ui, "v3_drop_big").is_some()
    });
    click(ui, "v3_drop_big");
    click(ui, "Content");
    pump_until("the grid", || find(ui, "label row 1").is_some());
    pump_until("first page", || row_count(ui) > 0);
    settle();
    // The whole table was one page, so the cursor is finished — and (the suspicion) still open.
    eprintln!(
        "locks while the Content tab is open: {}",
        psql(
            "SELECT string_agg(mode || ':' || granted, ',') FROM pg_locks l JOIN pg_class c ON c.oid = l.relation WHERE c.relname = 'v3_drop_big'"
        )
    );

    click(ui, "Drop selected");
    pump_until_with(
        &|| format!("the drop sheet; labels {:?}", labels(ui)),
        || find(ui, "SQL that will run").is_some(),
    );
    assert!(
        value(ui, "SQL that will run").contains("DROP TABLE"),
        "{}",
        value(ui, "SQL that will run")
    );
    // The sheet's button is "Drop" (its title, "Drop Table", is a caption).
    click(ui, "Drop");
    // The table must be gone within a few seconds; waiting forever is the bug.
    let started_at = std::time::Instant::now();
    let mut gone = false;
    while started_at.elapsed() < std::time::Duration::from_secs(8) {
        settle();
        if psql("SELECT count(*) FROM pg_tables WHERE tablename = 'v3_drop_big'") == "0" {
            gone = true;
            break;
        }
    }
    if !gone {
        eprintln!(
            "STILL THERE after 8 s. waiters: {}",
            psql(
                "SELECT pid, wait_event_type, state, left(query,60) FROM pg_stat_activity WHERE datname='bench' AND pid <> pg_backend_pid()"
            )
        );
    }
    assert!(
        gone,
        "DROP TABLE did not finish: the open Content tab holds a lock"
    );
    pump_until_with(
        &|| format!("the navigator to drop the entry; labels {:?}", labels(ui)),
        || find(ui, "v3_drop_big").is_none(),
    );
    psql("DROP TABLE IF EXISTS public.v3_drop_big");
}
