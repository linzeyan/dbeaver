//! F1 items 4, 5 and 6 on Redis. A file of its own: the UI test platform can be set once per process.
mod ui_common;
use ui_common::*;

fn cli(args: &[&str]) -> String {
    let mut a = vec!["redis-cli"];
    a.extend_from_slice(args);
    docker_exec("redis-test", &a).trim().to_owned()
}

fn open_group(ui: &dbclient_desktop::app::AppWindow, group: &str, key: &str) {
    click(ui, group);
    click(ui, "Content");
    pump_until_with(
        &|| format!("{key:?} in the grid; labels {:?}", labels(ui)),
        || cell(ui, 1, "key").as_deref() == Some(key),
    );
}

/// F1 items 4, 5 and 6: Redis has no transaction to hold, so no toolbar offers Manual Commit,
/// Commit or Rollback; the sidebar lists db0 and the databases that hold keys, not all sixteen
/// (which pushed every other connection off the screen); and one key reads `1 row`.
#[test]
#[ignore = "needs Redis: make db-up-redis"]
fn redis_has_no_transaction_buttons_and_lists_only_populated_databases() {
    cli(&["FLUSHALL"]);
    cli(&["SET", "f1:str", "hello"]);
    cli(&["-n", "5", "SET", "f1:other", "x"]);
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    connect_open_server(ui, "Redis", 56379);

    pump_until_with(&|| format!("db0; labels {:?}", labels(ui)), || {
        find(ui, "db0").is_some()
    });
    assert!(find(ui, "db5").is_some(), "{:?}", labels(ui));
    for empty in ["db1", "db2", "db15"] {
        assert!(
            find(ui, empty).is_none(),
            "{empty} holds nothing and is not listed: {:?}",
            labels(ui)
        );
    }

    click(ui, "db0");
    open_group(ui, "string", "f1:str");
    let no_tx = |where_: &str| {
        for control in ["Manual Commit", "Commit", "Rollback"] {
            assert!(
                find(ui, control).is_none(),
                "{where_}: {control} on a connection with no transactions: {:?}",
                labels(ui)
            );
        }
    };
    no_tx("Object toolbar");
    assert!(
        labels(ui).iter().any(|l| l.starts_with("1 row · ")),
        "the footer says `1 row`: {:?}",
        labels(ui)
    );
    assert!(!labels(ui).iter().any(|l| l.starts_with("1 rows")));
    show_query(ui);
    no_tx("Query toolbar");
}
