//! L2b-1: tabs are work surfaces on a shared connection. Opening an object twice focuses its tab;
//! two Object tabs on one connection see one transaction; closing one of a connection's tabs asks
//! nothing, closing its last one asks about the open transaction.
mod ui_common;
use dbclient_desktop::app::{AskUi, TxUi};
use slint::ComponentHandle;
use ui_common::*;

#[test]
fn object_tabs_share_one_session_and_its_transaction() {
    let h = Harness::init();
    let db = h.fixture_db();
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch("CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT); INSERT INTO notes VALUES (1,'a');")
        .unwrap();
    let started = h.build();
    let ui = &started.ui;
    settle();
    quick_connect_sqlite(ui, &db);
    let conn = db.display().to_string();
    let query = query_tab(&conn);

    // A click on a table opens its tab, on Content; a second click on it opens nothing new.
    open_content(ui, "items", "name row 1");
    assert_eq!(tab_titles(ui), [query.clone(), "items".to_owned()]);
    click(ui, "notes");
    pump_until("notes rows", || find(ui, "body row 1").is_some());
    assert_eq!(
        tab_titles(ui),
        [query.clone(), "items".to_owned(), "notes".to_owned()]
    );
    click(ui, "items");
    pump_until("items rows", || find(ui, "name row 1").is_some());
    assert_eq!(
        tab_titles(ui).len(),
        3,
        "reopening an object focuses its tab"
    );
    // The toolbar says which object and where.
    assert!(
        labels(ui).iter().any(|l| l == &format!("main @ {conn}")),
        "{:?}",
        labels(ui)
    );

    // Manual Commit on one tab is the connection's, so the other tab shows it too; and so does
    // the transaction a statement from a third tab leaves open.
    let tx = ui.global::<TxUi>();
    assert!(!tx.get_manual());
    click(ui, "Manual Commit");
    assert!(tx.get_manual());
    click(ui, "notes");
    pump_until("notes rows", || find(ui, "body row 1").is_some());
    assert!(tx.get_manual(), "the other tab sees the same mode");
    click(ui, &query);
    type_into(ui, "SQL editor", "UPDATE items SET qty = 9 WHERE id = 1");
    click(ui, "Run");
    pump_until("a transaction left open", || tx.get_open());
    click(ui, "notes");
    assert!(tx.get_open(), "...which the Object tab shows as its own");
    click(ui, "items");
    assert!(tx.get_open());

    // Closing a tab of the connection never closes the connection, nor asks.
    click(ui, "Close notes");
    click(ui, "Close items");
    assert_eq!(tab_titles(ui), std::slice::from_ref(&query));
    assert!(!ui.global::<AskUi>().get_open());

    // Its last tab does, so the transaction is asked about (another tab must remain: the last
    // tab of the window is never closed).
    click(ui, "New connection tab");
    click(ui, &format!("Close {query}"));
    let ask = ui.global::<AskUi>();
    assert!(ask.get_open(), "the open transaction must be asked about");
    assert!(
        ask.get_title().starts_with("Open transaction"),
        "{}",
        ask.get_title()
    );
    ask.invoke_answer(2);
    settle();
    assert!(tab_titles(ui).contains(&query), "Cancel keeps the tab");
    click(ui, &format!("Close {query}"));
    ask.invoke_answer(1);
    pump_until("the tab to close after Rollback", || {
        !tab_titles(ui).contains(&query)
    });
}
