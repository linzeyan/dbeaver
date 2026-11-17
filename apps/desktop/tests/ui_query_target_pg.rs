//! L2c: the Query tab's database picker on PostgreSQL. The menu lists the server's databases
//! (fetched when it opens), choosing one runs the same buffer on a session of its own, and going
//! back finds the first session instead of dialling a third (D1).
mod ui_common;
use dbclient_desktop::store::connections::{self, ConnectionFile, SavedConnection};
use dbclient_desktop::store::secrets::Vault;
use ui_common::*;

fn psql_in(db: &str, sql: &str) -> String {
    docker_exec(
        &pg_container(),
        &["psql", "-U", "bench", "-d", db, "-At", "-c", sql],
    )
}

#[test]
#[ignore = "needs PostgreSQL: make db-up (or PG_CONTAINER / PG_PORT)"]
fn the_database_picker_moves_a_query_tab_between_databases_of_one_server() {
    psql("DROP DATABASE IF EXISTS l2c_second WITH (FORCE)");
    psql("CREATE DATABASE l2c_second");
    let h = Harness::init();
    // Saved, so that D1 applies: sessions are shared by (saved id, database).
    let bench = SavedConnection {
        name: "Bench".into(),
        scheme: "postgres".into(),
        host: "127.0.0.1".into(),
        port: pg_port().to_string(),
        database: "bench".into(),
        user: "bench".into(),
        saves_password: true,
        ..SavedConnection::default()
    };
    h.vault.set_password(&bench.id, "bench").unwrap();
    connections::save(
        &h.config_dir(),
        &ConnectionFile {
            connections: vec![bench],
            ..Default::default()
        },
    )
    .unwrap();
    let started = h.build();
    let ui = &started.ui;
    settle();
    conn_action(ui, "Bench", "new-query");
    pump_until("a Query tab on Bench", || {
        tab_titles(ui) == [query_tab("Bench")]
    });

    assert_eq!(value(ui, "Query database"), "bench");
    type_into(ui, "SQL editor", "SELECT current_database() AS db");
    click(ui, "Run");
    pump_until("bench's answer", || cell(ui, 1, "db").is_some());
    assert_eq!(cell(ui, 1, "db").as_deref(), Some("bench"));
    wait_idle(ui);

    // The menu is fetched when it opens and lists both databases, the current one marked.
    click(ui, "Query database");
    pump_until_with(&|| format!("the database list; {:?}", labels(ui)), || {
        find(ui, "Use database l2c_second").is_some() && find(ui, "Use database bench").is_some()
    });
    click(ui, "Use database l2c_second");
    pump_until_with(&|| format!("the tab to move; {:?}", labels(ui)), || {
        value(ui, "Query database") == "l2c_second"
    });
    assert_eq!(
        value(ui, "SQL editor"),
        "SELECT current_database() AS db",
        "the buffer stays"
    );
    click(ui, "Run");
    pump_until_with(
        &|| format!("the second database's answer; {:?}", labels(ui)),
        || cell(ui, 1, "db").as_deref() == Some("l2c_second"),
    );
    wait_idle(ui);
    assert_eq!(
        tab_titles(ui),
        [query_tab("Bench")],
        "the title follows (same connection)"
    );
    assert_eq!(
        sidebar_counts(ui).0,
        1,
        "one connection row, two sessions under it"
    );

    // Back to the first: runs on bench again, and no third connection is made.
    let before = connections_to(pg_port());
    click(ui, "Query database");
    pump_until_with(&|| format!("the list again; {:?}", labels(ui)), || {
        find(ui, "Use database bench").is_some()
    });
    click(ui, "Use database bench");
    pump_until("the move back", || value(ui, "Query database") == "bench");
    click(ui, "Run");
    pump_until_with(
        &|| format!("bench's answer again; {:?}", labels(ui)),
        || cell(ui, 1, "db").as_deref() == Some("bench"),
    );
    assert_eq!(
        connections_to(pg_port()),
        before,
        "the first session was reused"
    );
    wait_idle(ui);

    // Restore: the tab is rebound to the second database again, the session is written, and the
    // next run of the app brings the tab back on that database (a saved id alone says `bench`).
    click(ui, "Query database");
    pump_until("the list", || find(ui, "Use database l2c_second").is_some());
    click(ui, "Use database l2c_second");
    pump_until("the move", || value(ui, "Query database") == "l2c_second");
    started.write_session();
    drop(started);
    let again = h.build();
    let ui = &again.ui;
    settle();
    // F1: a restored tab is not connected until Connect is pressed.
    assert!(find(ui, "Connect").is_some(), "{:?}", labels(ui));
    click(ui, "Connect");
    pump_until_with(
        &|| {
            format!(
                "the restored tab to connect on l2c_second; {:?}",
                labels(ui)
            )
        },
        || find(ui, "Query database").is_some() && value(ui, "Query database") == "l2c_second",
    );
    assert_eq!(tab_titles(ui), [query_tab("Bench")]);
    click(ui, "Run");
    pump_until_with(
        &|| format!("the restored tab's answer; {:?}", labels(ui)),
        || cell(ui, 1, "db").as_deref() == Some("l2c_second"),
    );
    drop(again);
    psql_in("bench", "DROP DATABASE IF EXISTS l2c_second WITH (FORCE)");
}
