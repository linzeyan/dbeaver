//! V5: a connection marked Read-only refuses to save an edit, with a clear message (MySQL).
mod ui_common;
use ui_common::*;

#[test]
#[ignore = "needs the MySQL container: make db-up-mysql"]
fn read_only_connection_refuses_edits() {
    let srv = mysql_fixture();
    srv.reset();
    let h = Harness::init();
    let started = h.build();
    let ui = &started.ui;
    settle();
    srv.connect(ui, true, false);
    srv.open_table(ui);
    let refusal = "this connection is read-only; edit the connection to allow changes";

    // Opening the inline editor is refused with the reason; nothing is staged.
    click(ui, "name row 1");
    press(ui, slint::platform::Key::Return);
    assert!(
        find(ui, "Cell value").is_none(),
        "no inline editor on a read-only connection"
    );
    assert!(labels(ui).contains(&refusal.to_owned()), "{:?}", labels(ui));
    assert!(
        find(ui, "Save the changes").is_none(),
        "nothing staged, so no edit bar"
    );
    assert_eq!(mark(ui, 1, "name"), "");

    // The same for a row added or deleted from the cell menu.
    click(ui, "Dismiss");
    context_item(ui, 3, "name", "Delete Row");
    assert!(labels(ui).contains(&refusal.to_owned()), "{:?}", labels(ui));
    assert_eq!(mark(ui, 3, "name"), "");
    assert!(find(ui, "Save the changes").is_none());
    assert_eq!(row_count(ui), 5);

    // The server's own view: untouched.
    assert_eq!(srv.items(), V5_ROWS);

    // A write typed into the Query tab is refused too, and the server's row stays as it was.
    run_in_query_tab(ui, "UPDATE v5_items SET qty = 77 WHERE id = 1", "Run");
    assert!(
        labels(ui)
            .iter()
            .any(|l| l.starts_with("Not run: this connection is read-only")),
        "the Query tab says why: {:?}",
        labels(ui)
    );
    assert_eq!(srv.items(), V5_ROWS, "a read-only connection ran an UPDATE");
}
