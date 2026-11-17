//! F3 items 3 and 4: a saved connection open on two databases lists both in the sidebar, each with
//! its own tree, and "Switch to X" opens a new Query tab on the session for X instead of moving
//! the session the tree belongs to.
mod ui_common;
use dbclient_desktop::app::{AppWindow, NavState};
use slint::{ComponentHandle, Model};
use ui_common::*;

fn row_of(ui: &AppWindow, label: &str) -> i32 {
    ui.global::<NavState>()
        .get_rows()
        .iter()
        .position(|r| r.label == label)
        .unwrap_or_else(|| panic!("no navigator row {label:?}; {:?}", labels(ui))) as i32
}

fn psql_in(db: &str, sql: &str) -> String {
    docker_exec(
        &pg_container(),
        &["psql", "-U", "bench", "-d", db, "-At", "-c", sql],
    )
}

#[test]
#[ignore = "needs PostgreSQL: PG_CONTAINER=pg-f3 PG_PORT=55433"]
fn two_databases_of_one_connection_each_show_their_tree() {
    psql("DROP DATABASE IF EXISTS f3_b");
    psql("CREATE DATABASE f3_b");
    psql("DROP TABLE IF EXISTS public.f3_a_only");
    psql("CREATE TABLE public.f3_a_only AS SELECT g AS id FROM generate_series(1, 2) g");
    psql_in(
        "f3_b",
        "CREATE TABLE public.f3_b_only AS SELECT g + 6 AS id FROM generate_series(1, 2) g",
    );

    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    open_new_form(ui);
    type_into(ui, "Name", "Shop");
    choose(ui, "Kind", "PostgreSQL");
    type_into(ui, "Host", "127.0.0.1");
    type_into(ui, "Port", &pg_port().to_string());
    type_into(ui, "Database", "bench");
    type_into(ui, "User", "bench");
    type_into(ui, "Password", "bench");
    click(ui, "Save");
    pump_until("the saved connection", || in_sidebar(ui, "Shop"));
    click(ui, "Connect");
    pump_until_with(&|| format!("the tree; {:?}", labels(ui)), || {
        find(ui, "f3_b").is_some() && find(ui, "public").is_some()
    });
    assert_eq!(tab_titles(ui), ["Query 1 · Shop"]);
    let nav = ui.global::<NavState>();

    // Item 4: Switch to f3_b opens a second Query tab; the first stays on bench.
    nav.invoke_switch_to(row_of(ui, "f3_b"));
    pump_until_with(&|| format!("the second tab; {:?}", labels(ui)), || {
        tab_titles(ui).len() == 2
    });
    assert_eq!(tab_titles(ui), ["Query 1 · Shop", "Query 2 · Shop"]);
    run_in_query_tab(ui, "SELECT current_database()", "Run");
    pump_until_with(&|| format!("f3_b answered; {:?}", labels(ui)), || {
        cell(ui, 1, "current_database").as_deref() == Some("f3_b")
    });
    click_tab(ui, "Query 1 · Shop");
    run_in_query_tab(ui, "SELECT current_database()", "Run");
    pump_until_with(&|| format!("bench answered; {:?}", labels(ui)), || {
        cell(ui, 1, "current_database").as_deref() == Some("bench")
    });

    // Item 3: both databases are expanded, each with its own `public`.
    pump_until_with(&|| format!("two trees; {:?}", labels(ui)), || {
        count(ui, "public") == 2
    });
    let rows: Vec<String> = nav.get_rows().iter().map(|r| r.label.to_string()).collect();
    let pos = |l: &str| rows.iter().position(|r| r == l).unwrap();
    assert!(
        pos("bench") < pos("f3_b") || pos("f3_b") < pos("bench"),
        "{rows:?}"
    );

    // Clicking a table under f3_b opens it on f3_b's session: the table exists only there.
    let b = pos("f3_b");
    let public_b = rows
        .iter()
        .enumerate()
        .skip(b)
        .find(|(_, r)| *r == "public")
        .map(|(i, _)| i as i32)
        .expect("f3_b has its own public");
    // `public` of a database that was just opened starts closed: open it.
    nav.invoke_row_toggled(public_b);
    pump_until_with(&|| format!("f3_b_only listed; {:?}", labels(ui)), || {
        find(ui, "f3_b_only").is_some()
    });
    click(ui, "f3_b_only");
    pump_until_with(&|| format!("f3_b_only's rows; {:?}", labels(ui)), || {
        cell(ui, 1, "id").as_deref() == Some("7")
    });
    assert_eq!(tab_titles(ui).len(), 3, "{:?}", tab_titles(ui));

    psql("DROP DATABASE IF EXISTS f3_b WITH (FORCE)");
    psql("DROP TABLE IF EXISTS public.f3_a_only");
}
