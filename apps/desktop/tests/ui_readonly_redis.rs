//! V5b: a Read-only Redis connection refuses writes typed in the Query tab (SET, DEL, FLUSHDB);
//! reads still run.
mod ui_common;
use ui_common::*;

fn cli(args: &[&str]) -> String {
    let mut a = vec!["redis-cli"];
    a.extend_from_slice(args);
    docker_exec("redis-test", &a).trim().to_owned()
}

#[test]
#[ignore = "needs Redis: make db-up-redis"]
fn read_only_redis_refuses_writes() {
    cli(&["FLUSHDB"]);
    cli(&["SET", "v5:ro", "keep"]);
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    connect_open_server_read_only(ui, "Redis", 56379);

    for write in ["SET v5:ro changed", "set v5:new 1", "DEL v5:ro", "FLUSHDB"] {
        assert_refused_read_only(ui, write);
        assert_eq!(
            cli(&["GET", "v5:ro"]),
            "keep",
            "a read-only connection ran {write:?}"
        );
    }
    assert_eq!(cli(&["DBSIZE"]), "1");

    // A read still runs.
    run_in_query_tab(ui, "GET v5:ro", "Run");
    pump_until_with(&|| format!("GET result; labels {:?}", labels(ui)), || {
        labels(ui).iter().any(|l| l == "keep")
    });
}
