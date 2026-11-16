//! V5: Redis through the UI — keyspace groups, Content of a string / hash / list key, the value
//! pane, an edit of a string value saved and read back with redis-cli, the Query tab.
mod ui_common;
use slint::platform::Key;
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

#[test]
#[ignore = "needs Redis: make db-up-redis"]
fn redis_ui_flows() {
    cli(&["FLUSHDB"]);
    cli(&["SET", "v5:str", "hello"]);
    cli(&["HSET", "v5:hash", "f1", "one", "f2", "two"]);
    cli(&["RPUSH", "v5:list", "a", "b", "c"]);
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    connect_open_server(ui, "Redis", 56379);

    // Navigator: the keyspace of db0, grouped by type.
    click(ui, "db0");
    for g in ["string", "hash", "list", "set", "zset", "stream"] {
        pump_until_with(&|| format!("group {g}; labels {:?}", labels(ui)), || {
            find(ui, g).is_some()
        });
    }

    // Content of a hash and a list: the key, its size and the value as JSON text.
    open_group(ui, "hash", "v5:hash");
    assert_eq!(cell(ui, 1, "size").as_deref(), Some("2"));
    assert_eq!(
        cell(ui, 1, "value").as_deref(),
        Some("{\"f1\":\"one\",\"f2\":\"two\"}")
    );
    open_group(ui, "list", "v5:list");
    assert_eq!(cell(ui, 1, "size").as_deref(), Some("3"));
    assert_eq!(cell(ui, 1, "value").as_deref(), Some("[\"a\",\"b\",\"c\"]"));

    // A string key; select its value and look at the value pane.
    open_group(ui, "string", "v5:str");
    assert_eq!(cell(ui, 1, "value").as_deref(), Some("hello"));
    click(ui, "value row 1");
    chord(ui, &[Key::Control, Key::Alt], "v");
    assert!(find(ui, "Value").is_some(), "value pane: {:?}", labels(ui));
    assert!(
        labels(ui).iter().any(|l| l == "5 characters"),
        "value pane: {:?}",
        labels(ui)
    );

    // Edit the string value and Save; redis-cli sees it.
    assert_eq!(cli(&["GET", "v5:str"]), "hello");
    edit_cell(ui, 1, "value", "world");
    assert_eq!(mark(ui, 1, "value"), "edited");
    click(ui, "Save the changes");
    assert!(
        labels(ui).iter().any(|l| l == "Saved 1 statement"),
        "{:?}",
        labels(ui)
    );
    pump_until_with(
        &|| {
            format!(
                "the edit to reach redis; GET = {:?}",
                cli(&["GET", "v5:str"])
            )
        },
        || cli(&["GET", "v5:str"]) == "world",
    );

    // Query tab: GET and HGETALL.
    run_in_query_tab(ui, "GET v5:str", "Run");
    pump_until_with(&|| format!("GET result; labels {:?}", labels(ui)), || {
        labels(ui).iter().any(|l| l == "world")
    });
    run_in_query_tab(ui, "HGETALL v5:hash", "Run");
    pump_until_with(
        &|| format!("HGETALL result; labels {:?}", labels(ui)),
        || labels(ui).iter().any(|l| l == "two"),
    );
    let ls = labels(ui);
    for want in ["f1", "one", "f2", "two"] {
        assert!(ls.iter().any(|l| l == want), "{want:?} in {ls:?}");
    }
}
