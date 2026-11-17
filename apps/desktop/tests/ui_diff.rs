//! V6 flow 7: Compare Schemas between two SQLite files with known differences.
mod ui_common;
use dbclient_desktop::app::DiffUi;
use slint::ComponentHandle;
use ui_common::*;

#[test]
fn schema_diff_names_the_differences() {
    let h = Harness::init();
    let left = h.fixture_db();
    let right = h.dir.path().join("right.db");
    rusqlite::Connection::open(&left)
        .unwrap()
        .execute_batch("CREATE TABLE only_left(a INTEGER);")
        .unwrap();
    rusqlite::Connection::open(&right)
        .unwrap()
        .execute_batch(
            "CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT, qty INTEGER, extra TEXT);
             CREATE TABLE only_right(b INTEGER);",
        )
        .unwrap();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &left);
    click(ui, "main");
    pump_until("left tables", || find(ui, "only_left").is_some());
    click(ui, "New connection tab");
    quick_connect_sqlite(ui, &right);
    click_last(ui, "main");
    pump_until("right tables", || find(ui, "only_right").is_some());
    // Database > Compare Schemas… calls this. The front tab (right.db) is the left side and the
    // sheet picks the other tab for the right.
    let g = ui.global::<DiffUi>();
    assert!(g.get_can_open());
    g.invoke_show();
    pump_until_with(&|| format!("the diff sheet; {:?}", labels(ui)), || {
        find(ui, "Compare").is_some() && g.get_open()
    });
    assert_ne!(
        value(ui, "Left schema"),
        value(ui, "Right schema"),
        "the two sides must be different tabs"
    );
    click(ui, "Compare");
    pump_until_with(&|| format!("the result; {:?}", labels(ui)), || {
        !g.get_busy() && !g.get_summary().is_empty()
    });
    let ls = labels(ui);
    for name in ["only_left", "only_right", "extra"] {
        assert!(ls.iter().any(|l| l == name), "{name} missing from {ls:?}");
    }
    // The markers are explained and the columns titled, naming the two sides: without them `<`
    // and `>` do not say which connection a row belongs to.
    let legend = g.get_legend().to_string();
    assert!(
        legend.contains("only in Left (") && legend.contains("only in Right ("),
        "{legend}"
    );
    assert!(ls.contains(&legend), "legend not on screen: {ls:?}");
    for title in ["Table", "Object", "Kind", "Detail"] {
        assert!(
            ls.iter().any(|l| l == title),
            "header {title} missing: {ls:?}"
        );
    }
    // `items` itself is present on both sides, so no relation row for it — only its column.
    eprintln!("summary: {}\nlabels: {ls:?}", g.get_summary());
    assert!(!g.get_summary().starts_with("No differences"));
}
