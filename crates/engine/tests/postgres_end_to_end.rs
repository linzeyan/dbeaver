//! The Phase 24 walk through the bench PostgreSQL (`make db-up db-seed`), as the Slint app
//! takes it: every step goes through `dbengine` and the core crates and nothing else.
//! `#[ignore]`d like every test that needs a server; run with `--run-ignored=only`.
//!
//! Browses the seeded 1M-row `public.bench_wide`, filters it, edits and saves in a scratch
//! table it creates and drops, runs and explains a query, exports CSV, imports it back,
//! transfers a table into a SQLite file, and diffs two schemas.

use dbconn::{EditedCell, RowEdits, RowUpdate};
use dbedit::{FilterOp, FilterRule, RowFilter, filter_clause};
use dbengine::ops::{browse, diff, edit, query, transfer};
use dbengine::{ConnectRequest, Connection};
use dbtransfer::{Format, Step};
use std::time::Duration;

const URL: &str = "postgres://bench:bench@127.0.0.1:55432/bench";

async fn open(url: &str) -> Connection {
    Connection::open(ConnectRequest {
        url: url.to_string(),
        bastion: None,
        timeout: Some(Duration::from_secs(10)),
    })
    .await
    .unwrap_or_else(|e| panic!("{url} should open: {e}"))
}

async fn run(conn: &Connection, sql: &str) -> u64 {
    let mut stream = query::run(conn, sql, 1000)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    let mut rows = 0;
    while let Some(batch) = stream.next_batch().await.unwrap() {
        rows += batch.num_rows() as u64;
    }
    rows
}

async fn scalar(conn: &Connection, sql: &str) -> String {
    dbconn::scalar_text(conn.driver().as_ref(), sql)
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the bench PostgreSQL: make db-up db-seed"]
async fn the_bench_postgres_end_to_end() {
    let pg = open(URL).await;
    let dialect = pg.dialect().expect("postgres has a dialect");
    let info = pg.driver().server_info().await.unwrap();
    eprintln!("connect: {} {}", info.product, info.version);

    // Browse all 1,000,000 rows through a cursor, 5,000 a page, as the grid pages.
    let started = std::time::Instant::now();
    let req = browse::BrowseRequest {
        schema: "public".into(),
        relation: "bench_wide".into(),
        ..Default::default()
    };
    let statement = browse::statement(&pg, &req);
    let (mut cursor, _cancel) = browse::open_cursor(&pg, &statement, 5000).await.unwrap();
    let mut rows = 0usize;
    while let Some(batch) = cursor.fetch().await.unwrap() {
        rows += batch.num_rows();
    }
    eprintln!(
        "browse: {rows} rows in {:?} via `{statement}`",
        started.elapsed()
    );
    assert_eq!(rows, 1_000_000);

    // Filter: the clause the filter bar writes, then the rows it keeps.
    let clause = filter_clause(
        pg.driver().as_ref(),
        dialect,
        &RowFilter {
            schema: "public".into(),
            relation: "bench_wide".into(),
            rules: vec![FilterRule {
                column: "id".into(),
                op: FilterOp::Between,
                value: Some("100".into()),
                second: Some("149".into()),
            }],
        },
    )
    .await
    .unwrap();
    let filtered = browse::statement(
        &pg,
        &browse::BrowseRequest {
            filter: Some(clause.clone()),
            ..req.clone()
        },
    );
    let kept = run(&pg, &filtered).await;
    eprintln!("filter: `{clause}` keeps {kept} rows");
    assert_eq!(kept, 50);

    // Edit + save in a scratch table.
    run(&pg, "DROP TABLE IF EXISTS public.phase24_scratch").await;
    run(
        &pg,
        "CREATE TABLE public.phase24_scratch (id integer PRIMARY KEY, name text)",
    )
    .await;
    run(
        &pg,
        "INSERT INTO public.phase24_scratch SELECT g, 'row ' || g FROM generate_series(1, 20) g",
    )
    .await;
    let cell = |c: &str, v: &str| EditedCell {
        column: c.into(),
        value: Some(v.into()),
    };
    let statements = edit::statements(
        &pg,
        &RowEdits {
            schema: "public".into(),
            relation: "phase24_scratch".into(),
            updates: vec![RowUpdate {
                key: vec![cell("id", "3")],
                set: vec![cell("name", "edited")],
            }],
            inserts: vec![],
            deletes: vec![dbconn::RowDelete {
                key: vec![cell("id", "4")],
            }],
        },
    )
    .await
    .unwrap();
    for s in &statements {
        eprintln!("edit: {s}");
        run(&pg, s).await;
    }
    assert_eq!(
        scalar(&pg, "SELECT name FROM public.phase24_scratch WHERE id = 3").await,
        "edited"
    );
    assert_eq!(
        scalar(&pg, "SELECT count(*) FROM public.phase24_scratch").await,
        "19"
    );

    // Query + explain.
    let q = "SELECT category, count(*) FROM public.bench_wide GROUP BY category";
    let groups = run(&pg, q).await;
    let explain = scalar(
        &pg,
        &format!(
            "{} {q}",
            dbsql::plan::prefix(&info.product).expect("a plan prefix")
        ),
    )
    .await;
    let plan = dbsql::plan::read(&info.product, &[vec![explain]]).expect("a plan tree");
    eprintln!(
        "query: {groups} groups; explain: {} top-level plan node(s)",
        plan.len()
    );

    // Export CSV, import it back.
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("scratch.csv");
    let (mut cur, _c) =
        browse::open_cursor(&pg, "SELECT * FROM public.phase24_scratch ORDER BY id", 100)
            .await
            .unwrap();
    let f = file.clone();
    let exported = tokio::task::spawn_blocking(move || {
        transfer::export(cur.as_mut(), Format::Csv, &f, None, &mut |_| true)
    })
    .await
    .unwrap()
    .unwrap();
    eprintln!("export csv: {exported} rows -> {}", file.display());
    assert_eq!(exported, 19);
    run(&pg, "DROP TABLE IF EXISTS public.phase24_copy").await;
    run(
        &pg,
        "CREATE TABLE public.phase24_copy (id integer PRIMARY KEY, name text)",
    )
    .await;
    let columns = transfer::file_columns(&file, Format::Csv).unwrap();
    let mapping = transfer::mapping_by_name(&columns, &["id".to_string(), "name".to_string()]);
    let (mut import, _s) = transfer::import_start(
        &pg,
        Format::Csv,
        &file,
        "public.phase24_copy",
        Some(mapping),
    )
    .await
    .unwrap();
    loop {
        match import.step().await.unwrap() {
            Step::Moved(_) => {}
            Step::Done(n) => {
                eprintln!("import: {n} rows");
                break;
            }
            Step::Stopped(_) => panic!("nobody stopped it"),
        }
    }
    assert_eq!(
        scalar(&pg, "SELECT count(*) FROM public.phase24_copy").await,
        "19"
    );
    assert_eq!(
        scalar(&pg, "SELECT name FROM public.phase24_copy WHERE id = 3").await,
        "edited"
    );

    // Transfer to a SQLite file.
    let lite_path = dir.path().join("out.db");
    std::fs::File::create(&lite_path).unwrap();
    let lite = open(&format!("sqlite://{}", lite_path.display())).await;
    run(
        &lite,
        "CREATE TABLE moved (id INTEGER PRIMARY KEY, name TEXT)",
    )
    .await;
    let (mut source, cancel) =
        browse::cursor_and_canceller(&pg, "SELECT id, name FROM public.phase24_copy", 7)
            .await
            .unwrap();
    let (mut moving, _stop) = transfer::transfer_start(&lite, "moved", cancel.into()).unwrap();
    loop {
        match moving.step(source.as_mut()).await.unwrap() {
            Step::Moved(_) => {}
            Step::Done(n) => {
                eprintln!("transfer to sqlite: {n} rows");
                break;
            }
            Step::Stopped(_) => panic!("nobody stopped it"),
        }
    }
    assert_eq!(scalar(&lite, "SELECT count(*) FROM moved").await, "19");

    // Diff two schemas: public (has the scratch tables) against reporting.
    let report = diff::compare(&pg, "public", &pg, "reporting")
        .await
        .unwrap();
    eprintln!(
        "diff public vs reporting: {} vs {} relations, {} differences",
        report.left_relations,
        report.right_relations,
        report.differences.len()
    );
    assert!(
        report
            .differences
            .iter()
            .any(|d| d.table == "phase24_scratch")
    );

    // A cursor holds its transaction (and an ACCESS SHARE lock) until it is dropped; the
    // transfer source reads phase24_copy, so it must go before that table can.
    drop(source);
    run(&pg, "DROP TABLE public.phase24_scratch").await;
    run(&pg, "DROP TABLE public.phase24_copy").await;
}
