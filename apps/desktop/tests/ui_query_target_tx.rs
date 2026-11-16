//! L2c / D7: moving a Query tab away from the last tab of a session that has an open transaction
//! asks the question Disconnect asks. Cancel keeps the binding; Rollback lets the tab go.
mod ui_common;
use dbclient_desktop::app::{AskUi, TxUi};
use dbclient_desktop::store::connections::{self, ConnectionFile, SavedConnection};
use slint::ComponentHandle;
use ui_common::*;

fn saved(name: &str, db: &std::path::Path) -> SavedConnection {
    SavedConnection {
        name: name.into(),
        scheme: "sqlite".into(),
        path: db.to_string_lossy().into_owned(),
        ..SavedConnection::default()
    }
}

#[test]
fn leaving_the_last_tab_of_a_session_with_an_open_transaction_asks_first() {
    let h = Harness::init();
    let shop = h.fixture_db();
    let archive = h.dir.path().join("archive.db");
    rusqlite::Connection::open(&archive).unwrap();
    connections::save(
        &h.config_dir(),
        &ConnectionFile {
            connections: vec![saved("Shop", &shop), saved("Archive", &archive)],
            ..Default::default()
        },
    )
    .unwrap();
    let started = h.build();
    let ui = &started.ui;
    settle();
    conn_action(ui, "Shop", "new-query");
    pump_until("a Query tab on Shop", || {
        tab_titles(ui) == [query_tab("Shop")]
    });

    // A statement in Manual Commit leaves a transaction open on Shop.
    let tx = ui.global::<TxUi>();
    click(ui, "Manual Commit");
    type_into(ui, "SQL editor", "UPDATE items SET qty = 99 WHERE id = 1");
    click(ui, "Run");
    pump_until("a transaction left open", || tx.get_open());

    // Choosing Archive asks; Cancel keeps the tab where it is.
    let ask = ui.global::<AskUi>();
    click(ui, "Query connection");
    click(ui, "Use connection Archive");
    assert!(ask.get_open(), "the open transaction must be asked about");
    assert!(
        ask.get_title().starts_with("Open transaction"),
        "{}",
        ask.get_title()
    );
    ask.invoke_answer(2);
    settle();
    assert_eq!(
        tab_titles(ui),
        [query_tab("Shop")],
        "Cancel keeps the binding"
    );
    assert_eq!(value(ui, "Query connection"), "Shop");
    assert!(tx.get_open());

    // Rollback ends it and the move goes through; Shop stays open (D7), with nothing pending.
    click(ui, "Query connection");
    click(ui, "Use connection Archive");
    assert!(ask.get_open());
    ask.invoke_answer(1);
    pump_until_with(
        &|| format!("the tab to move after Rollback; {:?}", tab_titles(ui)),
        || tab_titles(ui) == [query_tab("Archive")],
    );
    assert!(!ask.get_open());
    assert_eq!(sidebar_counts(ui).0, 2, "Shop is still open");
    let qty = rusqlite::Connection::open(&shop)
        .unwrap()
        .query_row("SELECT qty FROM items WHERE id = 1", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap();
    assert_eq!(qty, 5, "the update was rolled back");
}
