//! V3 item 9: etcd — put and get through the Query tab, the keys in the Content grid, Watch pane
//! showing events (from the app's own put and from etcdctl).
mod ui_common;
use ui_common::*;

fn etcdctl(args: &[&str]) -> String {
    let mut a = vec!["etcdctl"];
    a.extend_from_slice(args);
    docker_exec("etcd-test", &a)
}

fn run_statement(ui: &dbclient_desktop::app::AppWindow, text: &str) {
    show_query(ui);
    type_into(ui, "SQL editor", text);
    click(ui, "Run");
}

#[test]
#[ignore = "needs etcd: make db-up-etcd"]
fn etcd_put_get_watch() {
    etcdctl(&["del", "/v3test/", "--prefix"]);
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    open_new_form(ui);
    choose(ui, "Kind", "etcd");
    type_into(ui, "Host", "127.0.0.1");
    type_into(ui, "Port", "52379");
    click(ui, "Connect");
    settle();
    if labels(ui)
        .iter()
        .any(|l| l.starts_with("Enter the password for"))
    {
        all(ui, "Connect")
            .last()
            .unwrap()
            .invoke_accessible_default_action();
        settle();
    }
    pump_until_with(&|| format!("navigator; labels {:?}", labels(ui)), || {
        // The connection is open when its tree (the "keys" node) is in the sidebar.
        find(ui, "keys").is_some()
    });
    eprintln!("{:?}", labels(ui));

    // put through the Query tab; the server has it.
    run_statement(ui, "put /v3test/a one");
    pump_until_with(&|| format!("put outcome; labels {:?}", labels(ui)), || {
        etcdctl(&["get", "/v3test/a", "--print-value-only"]) == "one"
    });
    pump_until("the put to finish", || find(ui, "Run").is_some());

    // get through the Query tab: the grid shows the key and its value.
    run_statement(ui, "get /v3test/a");
    pump_until_with(&|| format!("get result; labels {:?}", labels(ui)), || {
        cell(ui, 1, "key").as_deref() == Some("/v3test/a")
    });
    assert_eq!(cell(ui, 1, "value").as_deref(), Some("one"));

    // The Content tab: the group `/v3test/` is a relation; its row is the key.
    click(ui, "Refresh");
    click(ui, "keys");
    pump_until_with(
        &|| format!("the key group; labels {:?}", labels(ui)),
        || find(ui, "/v3test/").is_some(),
    );
    click(ui, "/v3test/");
    click(ui, "Content");
    pump_until_with(&|| format!("the grid; labels {:?}", labels(ui)), || {
        find(ui, "key row 1").is_some()
    });
    assert_eq!(cell(ui, 1, "key").as_deref(), Some("/v3test/a"));
    assert_eq!(cell(ui, 1, "value").as_deref(), Some("one"));
    eprintln!("content labels: {:?}", labels(ui));

    // Watch the prefix.
    // F1: Watch is an icon button in the Content toolbar row, not a button alone on a row of its
    // own, and it is the one that says `Stop Watching` while the watch runs.
    assert!(find(ui, "Stop Watching").is_none());
    let (watch, refresh) = (get(ui, "Watch"), get(ui, "Reload rows"));
    assert!(
        (watch.absolute_position().y - refresh.absolute_position().y).abs() < 4.0,
        "Watch shares the row of Refresh: {:?} vs {:?}",
        watch.absolute_position(),
        refresh.absolute_position()
    );
    click(ui, "Watch");
    pump_until_with(
        &|| format!("the watch pane; labels {:?}", labels(ui)),
        || find(ui, "Stop watching").is_some() && find(ui, "Stop Watching").is_some(),
    );
    assert!(
        find(ui, "Watch").is_none(),
        "while watching the button says so"
    );
    settle();
    // An event from outside the app ...
    etcdctl(&["put", "/v3test/b", "from-etcdctl"]);
    pump_until_with(
        &|| format!("the etcdctl event; labels {:?}", labels(ui)),
        || {
            labels(ui)
                .iter()
                .any(|l| l.contains("/v3test/b") && l.contains("from-etcdctl"))
        },
    );
    // ... and one from the app's own put (Query tab), seen when we come back to the Content tab.
    run_statement(ui, "put /v3test/c from-the-app");
    pump_until("the put to finish", || find(ui, "Run").is_some());
    click_tab(ui, "/v3test/");
    pump_until_with(
        &|| format!("the app's own event; labels {:?}", labels(ui)),
        || {
            labels(ui)
                .iter()
                .any(|l| l.contains("/v3test/c") && l.contains("from-the-app"))
        },
    );
    click(ui, "Stop Watching");
    pump_until("the watch to stop", || find(ui, "Watch").is_some());
    assert!(find(ui, "Stop watching").is_none(), "the pane is gone");
    etcdctl(&["del", "/v3test/", "--prefix"]);
}
