//! F1 item 3: the read-only refusal is drawn like a statement that failed (error colour, the
//! Summary row as `error`), not as the muted grey of an idle hint that is easy to read as
//! "nothing happened". The wording stays.
mod ui_common;
use dbclient_desktop::app::QueryUi;
use slint::{ComponentHandle, Model};
use ui_common::*;

#[test]
fn a_read_only_refusal_is_an_error_not_a_hint() {
    let h = Harness::init();
    let db = h.fixture_db();
    let started = h.build();
    let ui = &started.ui;
    settle();
    tall_window(ui);
    open_new_form(ui);
    choose(ui, "Kind", "SQLite");
    type_into(ui, "Path", db.to_str().unwrap());
    click(ui, "Read-only");
    click(ui, "Connect");
    pump_until("the navigator", || find(ui, "main").is_some());

    // One statement: the message is the refusal, flagged as an error.
    assert_refused_read_only(ui, "UPDATE items SET name = 'x'");
    let q = ui.global::<QueryUi>();
    assert!(q.get_message_is_error(), "a refusal is drawn as an error");
    assert!(
        q.get_message()
            .starts_with("Not run: this connection is read-only")
    );

    // A script: its Summary has a row for the refusal, and the row says error.
    run_in_query_tab(ui, "UPDATE items SET name = 'y'; SELECT 1", "Run Script");
    pump_until_with(&|| format!("the Summary row; {:?}", labels(ui)), || {
        q.get_outcomes().iter().any(|o| o.status == "error")
    });
    let row = q
        .get_outcomes()
        .iter()
        .find(|o| o.status == "error")
        .unwrap();
    assert!(
        row.result
            .starts_with("Not run: this connection is read-only"),
        "{}",
        row.result
    );
}
