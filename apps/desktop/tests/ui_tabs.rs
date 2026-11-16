//! L2b-1/2: tabs are work surfaces on a shared connection. Opening an object twice focuses its tab;
//! two Object tabs on one connection see one transaction; closing tabs asks nothing and never
//! closes the connection (D7), Disconnect in the sidebar asks about the open transaction and then
//! closes the session and its tabs.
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

    // Closing a tab of the connection never closes the connection, nor asks, not even the last.
    click(ui, "Close notes");
    click(ui, "Close items");
    assert_eq!(tab_titles(ui), std::slice::from_ref(&query));
    assert!(!ui.global::<AskUi>().get_open());
    click(ui, &format!("Close {query}"));
    assert!(tab_titles(ui).is_empty());
    assert!(
        !ui.global::<AskUi>().get_open(),
        "the transaction is the connection's, and the connection stays"
    );
    assert!(find(ui, "New Query").is_some(), "the empty state is up");
    assert_eq!(sidebar_counts(ui).0, 1, "the connection is still open");

    // Disconnect asks about the open transaction, then closes the session and its tabs.
    conn_action(ui, &conn, "new-query");
    assert_eq!(tab_titles(ui).len(), 1, "New Query on an open connection");
    conn_action(ui, &conn, "disconnect");
    let ask = ui.global::<AskUi>();
    assert!(ask.get_open(), "the open transaction must be asked about");
    assert!(
        ask.get_title().starts_with("Open transaction"),
        "{}",
        ask.get_title()
    );
    ask.invoke_answer(2);
    settle();
    assert_eq!(
        tab_titles(ui).len(),
        1,
        "Cancel keeps the tab and the connection"
    );
    assert_eq!(sidebar_counts(ui).0, 1);
    conn_action(ui, &conn, "disconnect");
    ask.invoke_answer(1);
    pump_until("the session and its tabs to close after Rollback", || {
        tab_titles(ui).is_empty() && sidebar_counts(ui).0 == 0
    });
    assert!(
        find(ui, "main").is_none(),
        "the row is collapsed, its tree is gone"
    );
}
