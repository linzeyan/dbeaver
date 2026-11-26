//! F5: pages on a server whose statement has nowhere to put an offset. Redis lists keys with SCAN,
//! so the rows before a page are read and dropped by the engine; the pages must still be the
//! keyspace, each key once.
mod ui_common;
use slint::ComponentHandle;
use std::collections::BTreeSet;
use ui_common::*;

fn cli(args: &[&str]) -> String {
    let mut a = vec!["redis-cli"];
    a.extend_from_slice(args);
    docker_exec("redis-test", &a).trim().to_owned()
}

#[test]
#[ignore = "needs Redis: make db-up-redis"]
fn redis_pages_are_the_keyspace_each_key_once() {
    cli(&["FLUSHDB"]);
    cli(&[
        "EVAL",
        "for i = 1, 120 do redis.call('SET', string.format('f5p:%03d', i), 'v') end",
        "0",
    ]);
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    // Tall enough for a whole page of 50: the grid only builds the rows it draws.
    ui.window().set_size(slint::PhysicalSize::new(1400, 2200));
    settle();
    connect_open_server(ui, "Redis", 56379);
    click(ui, "db0");
    pump_until("the string group", || find(ui, "string").is_some());
    click(ui, "string");
    click(ui, "Content");

    let mut seen: BTreeSet<String> = BTreeSet::new();
    for (counts, rows) in [("Rows 1–50", 50), ("Rows 51–100", 50), ("Rows 101–120", 20)] {
        wait_page(ui, counts);
        let keys = column(ui, "key");
        assert_eq!(keys.len(), rows, "{counts}: {keys:?}");
        for key in keys {
            assert!(seen.insert(key.clone()), "{key} is on two pages ({counts})");
        }
        if rows == 50 {
            assert!(enabled(ui, "Next page"), "{counts}");
            click(ui, "Next page");
        }
    }
    assert!(
        !enabled(ui, "Next page"),
        "the last page has nothing after it"
    );
    let all: BTreeSet<String> = (1..=120).map(|i| format!("f5p:{i:03}")).collect();
    assert_eq!(seen, all);
    cli(&["FLUSHDB"]);
}
