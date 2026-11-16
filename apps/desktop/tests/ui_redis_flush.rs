//! V5: FLUSHDB on a Production-marked Redis connection asks first; Cancel flushes nothing.
mod ui_common;
use ui_common::*;

fn cli(args: &[&str]) -> String {
    let mut a = vec!["redis-cli"];
    a.extend_from_slice(args);
    docker_exec("redis-test", &a).trim().to_owned()
}

#[test]
#[ignore = "needs Redis: make db-up-redis"]
fn flushdb_on_production_asks_first() {
    cli(&["FLUSHDB"]);
    cli(&["SET", "v5:keep", "me"]);
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    tall_window(ui);
    open_new_form(ui);
    choose(ui, "Kind", "Redis");
    click(ui, "Production");
    connect_open_server(ui, "Redis", 56379);

    run_in_query_tab(ui, "FLUSHDB", "Run");
    let ls = labels(ui);
    assert!(
        ls.iter().any(
            |l| l.starts_with("Run a ") && l.ends_with("statement on a production connection?")
        ),
        "the question: {ls:?}"
    );
    assert_eq!(
        cli(&["GET", "v5:keep"]),
        "me",
        "nothing ran before the answer"
    );
    press(ui, slint::platform::Key::Return);
    assert!(
        find(ui, "Run Anyway").is_some(),
        "Return must not answer: {:?}",
        labels(ui)
    );
    click(ui, "Cancel");
    assert!(find(ui, "Run Anyway").is_none());
    assert_eq!(cli(&["GET", "v5:keep"]), "me", "Cancel flushed nothing");
}
